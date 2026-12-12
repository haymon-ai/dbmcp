//! JSON-schema generators for MCP tool input and output schemas.
//!
//! These helpers replace rmcp's default schema generators with versions that
//! strip the four metadata fields no MCP client consumes — root `$schema`, root
//! `title`, root `description`, and the `$defs` / `$ref` indirection — while
//! preserving every keyword the model and clients actually use. The tool routes
//! in [`crate::tool`] call [`input_schema`] / [`output_schema`] so the input and
//! output shapes are established at schema-generation time, not by
//! post-processing the `tools/list` response.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rmcp::model::JsonObject;
use schemars::JsonSchema;
use schemars::Schema;
use schemars::generate::SchemaSettings;
use serde_json::Value;

thread_local! {
    static SCHEMA_CACHE: Mutex<HashMap<TypeId, Arc<JsonObject>>> = Mutex::new(HashMap::new());
}

/// Returns the input JSON schema for the tool parameter type `T`.
///
/// Strips root `$schema`, `title`, and `description`, and inlines every
/// `$defs` / `$ref` indirection. Results are cached per [`TypeId`] in a
/// thread-local map, so repeated calls for the same `T` return the same
/// [`Arc`].
///
/// # Panics
///
/// Panics if `T`'s `JsonSchema` impl produces a non-object JSON value, which
/// would indicate a broken derive.
#[must_use]
pub fn input_schema<T: JsonSchema + Any>() -> Arc<JsonObject> {
    SCHEMA_CACHE.with(|cache| {
        cache
            .lock()
            .expect("schema cache poisoned")
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(build::<T>()))
            .clone()
    })
}

/// Returns the output JSON schema for the tool result type `T`.
///
/// Delegates to [`input_schema`] (same cache, same generation pipeline) and
/// enforces the MCP-spec invariant that the schema's root `type` is `"object"`.
///
/// # Panics
///
/// Panics when `T`'s schema does not have `"type": "object"` at the root, or
/// when `T`'s `JsonSchema` impl produces a non-object JSON value.
#[must_use]
pub fn output_schema<T: JsonSchema + Any>() -> Arc<JsonObject> {
    let schema = input_schema::<T>();
    match schema.get("type") {
        Some(Value::String(t)) if t == "object" => schema,
        other => panic!(
            "Invalid output schema for type `{}`: root `type` must be \"object\", got {:?}",
            type_name::<T>(),
            other,
        ),
    }
}

/// Builds the JSON schema object for `T` via schemars draft-2020-12.
///
/// Configures `inline_subschemas = true` to fold every `$defs` / `$ref` into
/// the parent, `meta_schema = None` to suppress the root `$schema` key
/// natively (schemars only inserts it when this is `Some`), and a root-only
/// transform that strips the `title`/`description` schemars derives from the
/// type's name and doc-comment.
///
/// Serializes with `serde_json::to_value` on purpose: that path runs schemars'
/// keyword ordering (`title`, `description`, `type`, … first); `to_value()`
/// would not, and every tool schema's key order would change.
fn build<T: JsonSchema>() -> JsonObject {
    let schema = SchemaSettings::draft2020_12()
        .with(|s| {
            s.inline_subschemas = true;
            s.meta_schema = None;
        })
        .with_transform(strip_root_metadata)
        .into_generator()
        .into_root_schema_for::<T>();
    let value = serde_json::to_value(&schema).expect("schema serializes to JSON");

    let Value::Object(object) = value else {
        panic!("schema for `{}` did not produce a JSON object", type_name::<T>());
    };
    object
}

/// Removes the root `title` and `description` keys MCP clients ignore.
///
/// Works as a schemars [`Transform`] via the
/// `impl<F: FnMut(&mut Schema)> Transform for F` blanket. Root-only: the
/// schemars generator calls each transform once on the root schema and never
/// recurses into subschemas unless the transform itself calls
/// [`transform_subschemas`][schemars::transform::transform_subschemas].
fn strip_root_metadata(schema: &mut Schema) {
    if let Some(object) = schema.as_object_mut() {
        object.shift_remove("title");
        object.shift_remove("description");
    }
}

#[cfg(test)]
mod tests {
    use super::{build, input_schema, output_schema};
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    /// Outer fixture struct whose schemars docs we expect to be stripped.
    #[derive(Deserialize, Serialize, JsonSchema)]
    #[schemars(title = "FixtureTitle", description = "Fixture root description.")]
    struct Fixture {
        /// Doc-comment kept on the property — must survive schema generation.
        name: String,
        nested: Nested,
    }

    #[derive(Deserialize, Serialize, JsonSchema)]
    struct Nested {
        value: u32,
    }

    /// Enum fixture schemars wraps in `anyOf` when optional.
    #[derive(Deserialize, Serialize, JsonSchema)]
    enum Mode {
        /// First mode.
        Fast,
        /// Second mode.
        Slow,
    }

    /// Flattened fixture whose `additionalProperties` schemars removes.
    #[derive(Deserialize, Serialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Strict {
        /// Required strict field.
        strict: u32,
    }

    /// Fixture with the shapes where schemars removes keys while building.
    #[derive(Deserialize, Serialize, JsonSchema)]
    struct Removals {
        /// Optional enum property.
        mode: Option<Mode>,
        /// Required plain property.
        count: u32,
        #[serde(flatten)]
        strict: Strict,
    }

    /// Distinct fixture to confirm the cache keys by type, not by name.
    #[derive(Deserialize, Serialize, JsonSchema)]
    struct OtherFixture {
        value: u32,
    }

    fn contains_key(value: &Value, key: &str) -> bool {
        match value {
            Value::Object(map) => map.contains_key(key) || map.values().any(|v| contains_key(v, key)),
            Value::Array(items) => items.iter().any(|v| contains_key(v, key)),
            _ => false,
        }
    }

    /// Fixture with non-alphabetical field order.
    #[derive(Deserialize, Serialize, JsonSchema)]
    struct OrderFixture {
        zeta: String,
        alpha: String,
        beta: String,
    }

    #[test]
    fn input_schema_strips_dollar_schema_title_and_description() {
        let schema = input_schema::<Fixture>();
        assert!(!schema.contains_key("$schema"), "root $schema not stripped: {schema:?}");
        assert!(!schema.contains_key("title"), "root title not stripped: {schema:?}");
        assert!(
            !schema.contains_key("description"),
            "root description not stripped: {schema:?}"
        );
        assert_eq!(schema.get("type"), Some(&Value::String("object".into())));
    }

    #[test]
    fn input_schema_inlines_nested_subschemas() {
        let schema = input_schema::<Fixture>();
        let value = Value::Object((*schema).clone());
        assert!(!contains_key(&value, "$defs"), "$defs not inlined: {value}");
        assert!(!contains_key(&value, "$ref"), "$ref not inlined: {value}");
    }

    #[test]
    fn input_schema_caches_by_type() {
        let first = input_schema::<Fixture>();
        let second = input_schema::<Fixture>();
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "same type should return cached Arc"
        );
        let other = input_schema::<OtherFixture>();
        assert!(
            !std::sync::Arc::ptr_eq(&first, &other),
            "different types must not share cache entry"
        );
    }

    #[test]
    fn output_schema_accepts_object_root() {
        let schema = output_schema::<Fixture>();
        assert_eq!(schema.get("type"), Some(&Value::String("object".into())));
        let again = output_schema::<Fixture>();
        assert!(std::sync::Arc::ptr_eq(&schema, &again));
    }

    #[test]
    #[should_panic(expected = "root `type` must be \"object\"")]
    fn output_schema_panics_on_non_object_root() {
        let _ = output_schema::<u32>();
    }

    #[test]
    fn build_preserves_properties() {
        let schema = build::<Fixture>();
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties survive generation");
        assert!(properties.contains_key("name"));
        assert!(properties.contains_key("nested"));
        let name = properties.get("name").and_then(Value::as_object).unwrap();
        assert_eq!(
            name.get("description").and_then(Value::as_str),
            Some("Doc-comment kept on the property — must survive schema generation."),
            "per-property descriptions must survive schema generation"
        );
    }

    #[test]
    fn properties_follow_field_order() {
        let keys = build::<OrderFixture>()
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties survive generation")
            .keys()
            .cloned()
            .collect::<Vec<_>>();

        assert_eq!(keys, ["zeta", "alpha", "beta"]);
    }

    #[test]
    fn root_keywords_follow_schemars_order() {
        let schema = build::<OrderFixture>();

        let keys = schema.keys().map(String::as_str).collect::<Vec<_>>();

        assert_eq!(keys, ["type", "properties", "required"]);
    }

    #[test]
    fn build_keeps_key_order_around_schemars_removals() {
        let text = serde_json::to_string(&build::<Removals>()).expect("serializes");
        let integer = |description: &str| serde_json::json!({"description": description, "type": "integer", "format": "uint32", "minimum": 0});
        let mode = |description: &str, name: &str| serde_json::json!({"description": description, "type": "string", "const": name});
        let expected = serde_json::json!({
            "type": "object",
            "properties": {
                "mode": {
                    "description": "Optional enum property.",
                    "anyOf": [
                        {
                            "description": "Enum fixture schemars wraps in `anyOf` when optional.",
                            "oneOf": [mode("First mode.", "Fast"), mode("Second mode.", "Slow")]
                        },
                        {"type": "null"}
                    ]
                },
                "count": integer("Required plain property."),
                "strict": integer("Required strict field.")
            },
            "required": ["count", "strict"]
        });
        assert_eq!(text, expected.to_string());
    }
}
