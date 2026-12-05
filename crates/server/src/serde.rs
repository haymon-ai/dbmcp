//! Field deserializers for tool request types, used with `#[serde(deserialize_with)]`.

use serde::{Deserialize, Deserializer};

/// Deserializes an optional name, trimmed; a blank one counts as unset.
///
/// # Errors
///
/// Returns the deserializer's error when the value is neither a string nor `null`.
pub fn non_blank<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
}
