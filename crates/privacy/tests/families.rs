//! Entity families through the redactor: a country cue picks the country label,
//! no cue gives the neutral label, and `hash` gives one suffix per family.

use dbmcp_privacy::redact::Redactor;
use dbmcp_types::privacy;
use secrecy::SecretString;
use serde_json::{Value, json};

/// `{column: value}` rows and the whole redacted cell.
const COLUMNS: &[(&str, &str, &str)] = &[
    ("passport_number", "123456789", "<PASSPORT>"),
    ("uk_passport", "123456789", "<PASSPORT_UK>"),
    ("us_passport_no", "123456789", "<PASSPORT_US>"),
    ("account_number", "12345678", "<BANK_ACCOUNT>"),
    ("account_number", "123456789", "<BANK_ACCOUNT_US>"),
    ("checking_account", "12345678", "<BANK_ACCOUNT_US>"),
    ("checking", "12345678", "<BANK_ACCOUNT_US>"),
    // Two letters and seven digits: no country member claims the shape.
    ("passport_number", "AB1234567", "<PASSPORT>"),
    ("document_number", "A12345678", "<PASSPORT_US>"),
    // Fails the ABA checksum.
    ("bank_routing_number", "123456789", "<BANK_CODE>"),
    ("bank_routing_number", "021000021", "<ROUTING_NUMBER_US>"),
];

/// Prose values in a `notes` column and the whole redacted cell.
const PROSE: &[(&str, &str)] = &[
    ("passport 123456789", "passport <PASSPORT>"),
    ("uk passport 123456789", "uk passport <PASSPORT_UK>"),
    ("HMPO 123456789", "HMPO <PASSPORT_UK>"),
    ("U.S. passport 123456789", "U.S. passport <PASSPORT_US>"),
    (
        "uk passport, us passport 123456789",
        "uk passport, us passport <PASSPORT>",
    ),
    ("account number 12345678", "account number <BANK_ACCOUNT>"),
    (
        "sort code 12-34-56 account 12345678",
        "sort code <SORT_CODE_UK> account <BANK_ACCOUNT_UK>",
    ),
    ("checking account 12345678", "checking account <BANK_ACCOUNT_US>"),
    ("checking 12345678", "checking <BANK_ACCOUNT_US>"),
    ("passport AB1234567", "passport <PASSPORT>"),
    ("travel 123456789", "travel <PASSPORT>"),
    // `account` ends the routing window, so the second value is the account.
    (
        "routing 021000021 account 123456789",
        "routing <ROUTING_NUMBER_US> account <BANK_ACCOUNT_US>",
    ),
    (
        "aba 021000021 acct 123456789",
        "aba <ROUTING_NUMBER_US> acct <BANK_ACCOUNT_US>",
    ),
    ("bank routing 123456789", "bank routing <BANK_CODE>"),
    // `bank` supports the value; the `routing` cue picks the US label.
    (
        "The bank routing number for the account is 092107438",
        "The bank routing number for the account is <BANK_ACCOUNT_US>",
    ),
    // Valid ICAO check digit: `PASSPORT_DE` and `ID_CARD_DE` (same charset and
    // check digit) both validate to the top score. `ID_CARD_DE` has no family,
    // so the tie stays on registration order, and `ID_CARD_DE` comes first.
    ("passport C01234565", "passport <ID_CARD_DE>"),
    // Invalid check digit: `PASSPORT_DE` drops it, `PASSPORT_US` keeps it.
    ("passport C01234567", "passport <PASSPORT_US>"),
];

/// Nested JSON values in a `data` column, the path to the leaf, and the leaf.
const NESTED: &[(&str, &str, &str, &str)] = &[
    ("traveller", "passport_number", "123456789", "<PASSPORT>"),
    ("traveller", "uk_passport", "123456789", "<PASSPORT_UK>"),
    ("bank", "account_number", "12345678", "<BANK_ACCOUNT>"),
    ("payment", "bank_routing_number", "123456789", "<BANK_CODE>"),
];

/// Builds the default redactor with `operator` and, for `hash`, a fixed key.
fn redactor(operator: privacy::Operator) -> Redactor {
    let config = privacy::Config {
        operator,
        key: Some(SecretString::from("0123456789abcdef0123456789abcdef".to_string())),
        ..privacy::Config::default()
    };
    Redactor::from_config(Some(&config))
        .expect("redactor builds")
        .expect("redaction enabled")
}

/// Redacts one row with the `replace` operator.
fn replace(row: Value) -> Value {
    let mut rows = [row];
    redactor(privacy::Operator::Replace).apply(&mut rows).expect("redacts");
    let [row] = rows;
    row
}

#[test]
fn column_name_picks_the_label() {
    for &(column, value, cell) in COLUMNS {
        assert_eq!(
            replace(json!({ column: value })),
            json!({ column: cell }),
            "{column}: {value}"
        );
    }
}

#[test]
fn prose_words_pick_the_label() {
    for &(value, cell) in PROSE {
        assert_eq!(replace(json!({ "notes": value })), json!({ "notes": cell }), "{value}");
    }
}

#[test]
fn json_key_path_picks_the_label() {
    for &(outer, inner, value, leaf) in NESTED {
        assert_eq!(
            replace(json!({ "data": { outer: { inner: value } } })),
            json!({ "data": { outer: { inner: leaf } } }),
            "{outer}.{inner}: {value}"
        );
    }
}

/// `{column: value}` rows a country cue alone must not redact: no member's own keyword is near.
const CUE_ONLY: &[(&str, &str)] = &[
    ("note", "Please update the routing number to 11939955 before Friday."),
    ("routing_number", "11939955"),
    ("note", "aba 11939955"),
    ("note", "reference number 11939955"),
    ("note", "sort code 12345678"),
    ("note", "her majesty 123456789"),
    ("note", "united states 123456789"),
    ("note", "account created 20240115"),
    ("account_id", "1029384756"),
];

#[test]
fn country_cue_alone_keeps_the_value() {
    for &(column, value) in CUE_ONLY {
        assert_eq!(
            replace(json!({ column: value })),
            json!({ column: value }),
            "{column}: {value}"
        );
    }
}

#[test]
fn hash_gives_one_suffix_per_family() {
    let mut rows = [
        json!({ "uk_passport": "123456789" }),
        json!({ "passport_number": "123456789" }),
    ];
    redactor(privacy::Operator::Hash).apply(&mut rows).expect("redacts");
    let uk = rows[0]["uk_passport"].as_str().expect("string cell");
    let neutral = rows[1]["passport_number"].as_str().expect("string cell");
    let suffix = |token: &str| token[token.len() - 17..token.len() - 1].to_string();
    assert!(uk.starts_with("<PASSPORT_UK_"), "{uk}");
    assert_eq!(&neutral[..neutral.len() - 17], "<PASSPORT_", "{neutral}");
    assert_eq!(suffix(uk), suffix(neutral));
}
