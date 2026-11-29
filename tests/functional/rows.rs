//! Row assertions shared by the per-backend functional tests.

use serde_json::Value;

/// Asserts that `rows` is one row whose cells, in column order, equal `expected`.
pub fn assert_cells(query: &str, rows: &[Value], expected: &[Value]) {
    let [row] = rows else {
        panic!("{query}: expected one row, got {rows:?}");
    };
    let cells: Vec<&Value> = row.as_object().expect("row object").values().collect();
    let expected: Vec<&Value> = expected.iter().collect();
    assert_eq!(cells, expected, "{query}");
}

/// Asserts that both `policy_json` rows hash to the token every backend gives the document.
pub fn assert_json_doc_tokens(rows: &[Value]) {
    let tokens: Vec<&Value> = rows.iter().map(|row| &row["doc"]).collect();
    assert_eq!(tokens, [&Value::from("<EMAIL_ADDRESS_99d56b6c8655cf90>"); 2]);
}
