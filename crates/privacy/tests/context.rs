//! Context-required recognizers through the redactor: business numbers stay, real ones go.

use dbmcp_privacy::redact::Redactor;
use dbmcp_types::privacy;
use serde_json::json;

/// Business identifiers that share a recognizer's shape and check digit.
const KEPT: &[(&str, &str)] = &[
    ("sku", "123456789"),
    ("sku", "482913765"),
    ("customer_ref", "046454286"),
    ("order_id", "AB1234563"),
    ("barcode", "021000021"),
    ("product_code", "011000015"),
    ("invoice_no", "078051121"),
    ("notes", "Order 482913765 shipped"),
    ("sku", "123456601"),
    ("ticket_id", "9434765919"),
    ("order_id", "1234567893"),
    ("voucher", "A123456780"),
    ("batch", "911701234"),
    ("barcode", "0109878087741"),
    ("part_no", "04-1234567"),
    ("order_ref", "AB123456"),
    ("ticket", "T22000129"),
    ("sku", "DE123456788"),
    ("barcode", "0081508150001"),
    // Columns whose names hold a generic word, not an identifier's keyword.
    ("provider_id", "1234567893"),
    ("seriennummer", "T22000129"),
    ("rezept_id", "123456601"),
    ("tax_rate_id", "911701234"),
    ("security_code", "078051121"),
    ("association_id", "021000021"),
    ("canada_store_id", "046454286"),
    ("medical_device_id", "AB1234563"),
    ("account_ref", "12345678903"),
    ("notes", "employer identification 07-1234567"),
    // 5-digit values without a postcode keyword.
    ("reference", "75008"),
    ("order_id", "10115"),
    // BIC shapes without a BIC keyword.
    ("notes", "DEUTDEFF"),
    ("reference", "DEUTDEFF500"),
    // A bare `swift` is no BIC keyword: Swift-language columns and status words.
    ("swift_status", "VERIFIED"),
    ("notes", "SWIFT: REQUIRED"),
    // BIC-shaped values are never VAT numbers.
    ("vat_id", "DEUTDEFF500"),
    // Grouped Steuer-IDs and 5/5 slash numbers need a keyword.
    ("notes", "12 345 678 903"),
    ("reference", "93815/08152"),
    // Mixed separators are no grouped Steuer-ID.
    ("steuer_id", "12 345-678.903"),
    // Printed passport and ID card numbers carry no check digit and need a keyword.
    ("order_id", "K34L6GT77"),
    ("reference", "WRNK9L4K9"),
    ("notes", "boarding pass FC7H9R2K1"),
    // Letter and nine digits with a passing ICAO check digit, without a keyword.
    ("sku", "G123456786"),
    ("reference", "L123456781"),
    // National phone shapes without a phone keyword, and dates under one.
    ("reference", "555-123-4567"),
    ("order_id", "(415) 555-2671"),
    ("notes", "Invoice 030 12345678"),
    ("last_call_date", "01.02.2024"),
    ("mobile_updated", "2024-01-02"),
    ("last_call_date", "01022024"),
    ("last_call_date", "01 02 2024"),
    ("last_call_date", "01. 02. 2024"),
    ("last_call_at", "01.02.2024-10:30"),
    ("call_hours", "08.00-17.00"),
    ("notes", "Call us 09.00 - 18.00"),
];

/// Real identifiers with a keyword in the text or the column name, and their entity.
const REDACTED: &[(&str, &str, &str)] = &[
    ("ssn", "078051121", "US_SSN"),
    ("notes", "SSN 078051121", "US_SSN"),
    ("notes", "Her ssn is 078-05-1121", "US_SSN"),
    ("value", "078-05-1121", "US_SSN"),
    ("sin", "046454286", "SIN_CA"),
    ("notes", "social insurance 046-454-286", "SIN_CA"),
    ("notes", "social insurance number 046 454 286", "SIN_CA"),
    ("notes", "SIN: 046 454 286", "SIN_CA"),
    ("dea_number", "AB1234563", "MEDICAL_LICENSE_US"),
    ("notes", "DEA #: AB1234563", "MEDICAL_LICENSE_US"),
    ("routing_number", "021000021", "ROUTING_NUMBER_US"),
    ("notes", "aba 021000021", "ROUTING_NUMBER_US"),
    ("notes", "bank routing 021000021", "ROUTING_NUMBER_US"),
    ("lanr", "123456601", "LIFETIME_PHYSICIAN_NUMBER_DE"),
    (
        "notes",
        "lebenslange Arztnummer 123456601",
        "LIFETIME_PHYSICIAN_NUMBER_DE",
    ),
    ("nhs_number", "9434765919", "NHS_NUMBER"),
    ("notes", "national health service 943 476 5919", "NHS_NUMBER"),
    ("npi", "1234567893", "NPI_US"),
    ("notes", "provider identifier 1234567893", "NPI_US"),
    ("steuer_id", "12345678903", "TAX_ID_DE"),
    ("notes", "Steuer-ID 65929970489", "TAX_ID_DE"),
    ("kvnr", "A123456780", "HEALTH_INSURANCE_DE"),
    ("notes", "Krankenversichertennummer A123456780", "HEALTH_INSURANCE_DE"),
    ("itin", "911701234", "ITIN"),
    ("value", "912-72-1234", "ITIN"),
    ("notes", "post code SW1A 1AA", "POSTCODE_UK"),
    ("notes", "Steuernummer: 0981508150999", "TAX_NUMBER_DE"),
    ("value", "123/456/78901", "TAX_NUMBER_DE"),
    ("ein", "04-1234567", "TAX_ID_EIN"),
    ("notes", "EIN 04-1234567", "TAX_ID_EIN"),
    ("notes", "national insurance number AB123456", "NINO_UK"),
    ("value", "AB123456C", "NINO_UK"),
    ("notes", "Ausweis Nr. T22000129", "ID_CARD_DE"),
    ("vat_id", "DE123456788", "VAT_NUMBER"),
    ("notes", "USt-IdNr. DE123456788", "VAT_NUMBER"),
    // 5-digit postcodes: German keywords label POSTCODE_DE, generic ones POSTCODE.
    ("address", "Hauptstraße 5, 10115 Berlin", "POSTCODE"),
    ("zip_code", "75008", "POSTCODE"),
    ("adresse", "12 rue X, 75008 Paris", "POSTCODE"),
    ("plz", "10115", "POSTCODE_DE"),
    ("notes", "PLZ 10115", "POSTCODE_DE"),
    // Keywords of both kinds: the column says `address`, the text says `Straße`.
    ("address", "Straße 5, 10115 Berlin", "POSTCODE_DE"),
    ("zip", "00501", "POSTCODE"),
    // ZIP+4 near both an SSN and a postcode keyword: a valid SSN wins, others stay POSTCODE.
    ("notes", "SSN or zip 10583-1712", "US_SSN"),
    ("notes", "SSN or zip 95083-1712", "POSTCODE"),
    // ZIP+4 under a German keyword only: still one POSTCODE span.
    ("plz", "94105-1234", "POSTCODE"),
    // Codes the German pattern rejects: the generic one takes them under German keywords.
    ("plz", "99999", "POSTCODE"),
    ("plz", "00501", "POSTCODE"),
    ("notes", "social insurance 046454286", "SIN_CA"),
    // camelCase and PascalCase column names split into keywords.
    ("socialSecurityNumber", "078051121", "US_SSN"),
    ("SSNNumber", "078051121", "US_SSN"),
    ("routingNumber", "021000021", "ROUTING_NUMBER_US"),
    ("VatId", "DE123456788", "VAT_NUMBER"),
    // International phone numbers; only a bare `00` digit run needs a keyword.
    ("phone", "0049301234567", "PHONE_NUMBER"),
    ("notes", "+49 30 1234567", "PHONE_NUMBER"),
    ("notes", "0049 30 1234567", "PHONE_NUMBER"),
    // National phone numbers need a keyword in the column name or the text.
    ("phone", "(415) 555-2671", "PHONE_NUMBER"),
    ("phone", "030 12345678", "PHONE_NUMBER"),
    ("phone", "06.12.34.56.78", "PHONE_NUMBER"),
    ("fax", "030 12345678", "PHONE_NUMBER"),
    ("telefon", "0221 1234567", "PHONE_NUMBER"),
    ("phonenumber", "555-123-4567", "PHONE_NUMBER"),
    ("notes", "Handy: 0171 1234567", "PHONE_NUMBER"),
    ("bic", "DEUTDEFF500", "BIC_CODE"),
    ("swift_code", "COBADEFFXXX", "BIC_CODE"),
    ("notes", "SWIFT code: BNPAFRPPXXX", "BIC_CODE"),
    ("notes", "VAT and BIC DEUTDEFF500", "BIC_CODE"),
    // Keywords match with accents folded; German umlauts also as ae, oe, ue.
    ("fuehrerscheinnummer", "BO12345678A", "DRIVING_LICENCE_DE"),
    ("fuhrerscheinnummer", "BO12345678A", "DRIVING_LICENCE_DE"),
    ("führerscheinnummer", "BO12345678A", "DRIVING_LICENCE_DE"),
    ("fu\u{308}hrerscheinnummer", "BO12345678A", "DRIVING_LICENCE_DE"),
    ("numero_nas", "046454286", "SIN_CA"),
    ("notes", "numéro d'assurance sociale 046 454 286", "SIN_CA"),
    ("FuehrerscheinNr", "BO12345678A", "DRIVING_LICENCE_DE"),
    ("notes", "Fuehrerschein BO12345678A", "DRIVING_LICENCE_DE"),
    ("strasse", "Strasse 5, 10115 Berlin", "POSTCODE_DE"),
    // Grouped Steuer-IDs and the Baden-Württemberg Steuernummer.
    ("notes", "Steueridentifikationsnummer: 12 345 678 903", "TAX_ID_DE"),
    ("steuer_id", "12-345-678-903", "TAX_ID_DE"),
    ("steuer_id", "12.345.678.903", "TAX_ID_DE"),
    ("steuernummer", "93815/08152", "TAX_NUMBER_DE"),
    ("notes", "St.-Nr. 93815/08152", "TAX_NUMBER_DE"),
    ("reisepassnummer", "K34L6GT77", "PASSPORT_DE"),
    ("notes", "Reisepass C01X00T47", "PASSPORT_DE"),
    ("notes", "Pass-Nr.: F12345671", "PASSPORT_DE"),
    ("mrz", "C01X00T478", "PASSPORT_DE"),
    (
        "notes",
        "Please update the Ausweisnummer to WRNK9L4K9 before Friday.",
        "ID_CARD_DE",
    ),
    ("ausweisnummer", "L01X00T47", "ID_CARD_DE"),
    ("ausweisnummer", "L01X00T471", "ID_CARD_DE"),
    ("ausweisnummer", "ZNK6C44H5", "ID_CARD_DE"),
    // The keyword, not the first letter, tells a passport from an ID card.
    ("ausweisnummer", "C01X00T47", "ID_CARD_DE"),
    ("reisepassnummer", "L01X00T47", "PASSPORT_DE"),
];

/// Redacts one `{column: value}` row with the `replace` operator.
async fn redact(column: &str, value: &str) -> String {
    let config = privacy::Config {
        operator: privacy::Operator::Replace,
        ..privacy::Config::default()
    };
    let redactor = Redactor::from_config(Some(&config))
        .expect("redactor builds")
        .expect("redaction enabled");
    let rows = redactor
        .redact_rows(vec![json!({ column: value })])
        .await
        .expect("redacts");
    rows[0][column].as_str().expect("string cell").to_string()
}

#[tokio::test]
async fn business_numbers_without_context_stay() {
    for (column, value) in KEPT {
        assert_eq!(redact(column, value).await, *value, "{column}: {value}");
    }
}

#[tokio::test]
async fn identifiers_with_context_are_redacted() {
    for (column, value, entity) in REDACTED {
        let out = redact(column, value).await;
        assert!(out.contains(&format!("<{entity}>")), "{column}: {value} became {out}");
    }
}

#[tokio::test]
async fn two_national_phone_numbers_in_one_cell_are_both_redacted() {
    let cases = [
        ("phone", "555-123-4567 555-987-6543", "<PHONE_NUMBER> <PHONE_NUMBER>"),
        (
            "notes",
            "Phone: 030 1234567\n0171 7654321",
            "Phone: <PHONE_NUMBER>\n<PHONE_NUMBER>",
        ),
    ];
    for (column, value, expected) in cases {
        assert_eq!(redact(column, value).await, expected, "{column}: {value}");
    }
}

/// Builds the default redactor with the `replace` operator.
fn replacer() -> Redactor {
    let config = privacy::Config {
        operator: privacy::Operator::Replace,
        ..privacy::Config::default()
    };
    Redactor::from_config(Some(&config))
        .expect("redactor builds")
        .expect("redaction enabled")
}

#[test]
fn cvv_under_a_card_keyword_column_is_redacted() {
    let mut rows = vec![
        json!({ "cvv": "123" }),
        json!({ "card_verification_value": "4567" }),
        json!({ "payment": { "cCVV": "789" } }),
    ];
    replacer().apply(&mut rows).expect("redacts");
    assert_eq!(
        rows,
        vec![
            json!({ "cvv": "<CVV>" }),
            json!({ "card_verification_value": "<CVV>" }),
            json!({ "payment": { "cCVV": "<CVV>" } }),
        ]
    );
}

#[test]
fn numeric_cvv_under_a_card_keyword_column_is_redacted() {
    let mut rows = vec![json!({ "cvv": 123 }), json!({ "card": { "cvc": 4567 } })];
    replacer().apply(&mut rows).expect("redacts");
    assert_eq!(
        rows,
        vec![json!({ "cvv": "<CVV>" }), json!({ "card": { "cvc": "<CVV>" } })]
    );
}

#[test]
fn checksum_valid_numbers_under_a_keyword_are_redacted() {
    let mut rows = vec![json!({
        "credit_card": 4_111_111_111_111_111_u64,
        "sin": 130_692_544,
        "nhs_number": 9_434_765_919_u64,
    })];
    replacer().apply(&mut rows).expect("redacts");
    assert_eq!(
        rows,
        vec![json!({ "credit_card": "<CREDIT_CARD>", "sin": "<SIN_CA>", "nhs_number": "<NHS_NUMBER>" })]
    );
}

#[test]
fn numbers_under_a_parent_keyword_or_with_decimals_stay_numbers() {
    let mut rows = vec![json!({
        "address": { "lat": 52.52001, "floor": 12345 },
        "shipping_cost": 12500.75,
        "cvv_check": { "http_status": 200 },
    })];
    let expected = rows.clone();
    replacer().apply(&mut rows).expect("redacts");
    assert_eq!(rows, expected);
}

#[test]
fn numbers_without_a_keyword_stay_numbers() {
    let mut rows = vec![json!({ "quantity": 123, "price": 4567.5, "id": 4_111_111_111_111_111_u64 })];
    let expected = rows.clone();
    replacer().apply(&mut rows).expect("redacts");
    assert_eq!(rows, expected);
}

#[test]
fn cvv_after_a_card_keyword_in_text_is_redacted() {
    let redactor = replacer();
    for (text, expected) in [
        ("Please update the CVV to 123", "Please update the CVV to <CVV>"),
        ("invalid cvv 123 for card", "invalid cvv <CVV> for card"),
        ("card verification value: 123", "card verification value: <CVV>"),
        ("cvv 123 exp 12/2027", "cvv <CVV> exp 12/2027"),
        (
            "LINE 1: SELECT cvv FROM cards WHERE id = 1234",
            "LINE 1: SELECT cvv FROM cards WHERE id = 1234",
        ),
        (
            "syntax error near 'cvv LIMIT 1000' at line 1",
            "syntax error near 'cvv LIMIT 1000' at line 1",
        ),
        ("WHERE cvv > 100 AND id = 1234", "WHERE cvv > <CVV> AND id = 1234"),
        ("WHERE cvv = 123", "WHERE cvv = <CVV>"),
        (
            "Key (cvv_on_file)=(123) already exists.",
            "Key (cvv_on_file)=(<CVV>) already exists.",
        ),
        ("cvv updated_by 123", "cvv updated_by <CVV>"),
    ] {
        assert_eq!(redactor.redact_text(text).expect("redacts"), expected, "{text}");
    }
}

#[test]
fn digits_without_a_card_keyword_stay() {
    let mut rows = vec![json!({ "quantity": "123" }), json!({ "cid": "123" })];
    let redactor = replacer();
    redactor.apply(&mut rows).expect("redacts");
    assert_eq!(rows, vec![json!({ "quantity": "123" }), json!({ "cid": "123" })]);
    assert_eq!(
        redactor.redact_text("order 123 shipped").expect("redacts"),
        "order 123 shipped"
    );
}

/// A generated, high-entropy 40-character AWS secret access key.
const AWS_SECRET: &str = "E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE";

#[test]
fn aws_secret_under_a_secret_key_column_is_redacted() {
    let columns = [
        "aws_secret_access_key",
        "secretAccessKey",
        "secretkey",
        "awssecretkey",
        "aws_secret",
    ];
    let mut rows: Vec<_> = columns.iter().map(|c| json!({ *c: AWS_SECRET })).collect();
    replacer().apply(&mut rows).expect("redacts");
    let expected: Vec<_> = columns.iter().map(|c| json!({ *c: "<API_KEY>" })).collect();
    assert_eq!(rows, expected);
}

#[test]
fn aws_secret_with_json_escaped_slashes_is_redacted() {
    // MariaDB and SQLite JSON is text: an encoder may have escaped `/` as `\/`.
    let text = r#"{"SecretAccessKey":"E894OSrUjap0KPCYnYh5iF7\/TawspYDuXPEiSoGE"}"#;
    let mut rows = vec![json!({ "doc": text })];
    replacer().apply(&mut rows).expect("redacts");
    assert_eq!(rows, vec![json!({ "doc": r#"{"SecretAccessKey":"<API_KEY>"}"# })]);
}

#[test]
fn aws_secret_after_a_secret_key_keyword_in_text_is_redacted() {
    let redactor = replacer();
    for (text, expected) in [
        (
            format!("AWS_SECRET_ACCESS_KEY={AWS_SECRET}"),
            "AWS_SECRET_ACCESS_KEY=<API_KEY>",
        ),
        (
            format!("aws.secret_access_key = {AWS_SECRET}"),
            "aws.secret_access_key = <API_KEY>",
        ),
        (
            format!("the secret access key is {AWS_SECRET}"),
            "the secret access key is <API_KEY>",
        ),
        (format!("AWS_SECRET_KEY={AWS_SECRET}"), "AWS_SECRET_KEY=<API_KEY>"),
        (format!("aws.secretKey={AWS_SECRET}"), "aws.secretKey=<API_KEY>"),
        (format!("secretKey: {AWS_SECRET}"), "secretKey: <API_KEY>"),
    ] {
        assert_eq!(redactor.redact_text(&text).expect("redacts"), expected, "{text}");
    }
}

#[test]
fn aws_secret_shaped_values_without_a_real_key_stay() {
    let mut rows = vec![
        json!({ "note": AWS_SECRET }),
        json!({ "secret_key": "da39a3ee5e6b4b0d3255bfef95601890afd80709" }),
        json!({ "aws_secret_access_key": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY" }),
        json!({ "aws_secret_access_key": "je7MtGbClwBF/2Zp9Utk/h3yCo8nvbEXAMPLEKEY" }),
    ];
    let expected = rows.clone();
    let redactor = replacer();
    redactor.apply(&mut rows).expect("redacts");
    assert_eq!(rows, expected);
    for text in [
        format!("secret_key=ab/{AWS_SECRET}"),
        format!("secret_key={AWS_SECRET}+cd"),
    ] {
        assert_eq!(redactor.redact_text(&text).expect("redacts"), text);
    }
}

/// A PostgreSQL unique-violation message quoting `column` and `value`.
fn unique_violation(column: &str, value: &str) -> String {
    format!(
        "duplicate key value violates unique constraint \"customers_{column}_key\" \
         DETAIL: Key ({column})=({value}) already exists."
    )
}

#[test]
fn identifiers_after_a_snake_or_camel_case_column_in_text_are_redacted() {
    let redactor = replacer();
    for (column, value, entity) in [
        ("nhs_number", "9434765919", "NHS_NUMBER"),
        ("dea_number", "AB1234563", "MEDICAL_LICENSE_US"),
        ("routing_number", "021000021", "ROUTING_NUMBER_US"),
        ("steuer_id", "12345678903", "TAX_ID_DE"),
        ("vat_id", "DE123456788", "VAT_NUMBER"),
        ("zip_code", "75008", "POSTCODE"),
        ("socialSecurityNumber", "078051121", "US_SSN"),
        ("\"routingNumber\"", "021000021", "ROUTING_NUMBER_US"),
        ("\"VatId\"", "DE123456788", "VAT_NUMBER"),
    ] {
        let text = unique_violation(column, value);
        let out = redactor.redact_text(&text).expect("redacts");
        assert_eq!(out, text.replace(value, &format!("<{entity}>")), "{column}: {value}");
    }
}

#[test]
fn business_numbers_after_a_snake_case_column_in_text_stay() {
    let redactor = replacer();
    for (column, value) in [
        ("order_id", "9434765919"),
        ("customer_ref", "046454286"),
        ("sku", "123456789"),
    ] {
        let text = unique_violation(column, value);
        assert_eq!(redactor.redact_text(&text).expect("redacts"), text, "{column}: {value}");
    }
}
