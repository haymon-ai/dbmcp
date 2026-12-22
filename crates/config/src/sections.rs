//! Root config sections a caller of the loader owns, beside the dbmcp settings.
//!
//! A [`Configuration`] is a serde type whose fields are extra root sections
//! (`auth:`, ...). Its JSON Schema fragment is derived from the type
//! ([`fragment`]), never written by hand. A build may bring several; their
//! sections must not overlap, nor name a dbmcp section.
//!
//! [`load_with`] runs the loader with every fragment merged into the config
//! schema, so unknown keys and wrong types in those sections fail with the
//! same value-free errors as dbmcp settings. The sections merge over every
//! config file by the YAML rules of the dbmcp settings (later file wins per
//! key, lists replace, null is a no-op) and come back as [`Sections`]; each
//! owner takes its own with [`Sections::take`]. Required fields are checked
//! there, after the merge, since one file may set only some keys.
//!
//! `${}` interpolation yields text, so it works in string fields only: unlike
//! dbmcp settings, a section's integer or boolean field takes no
//! `${PORT}` or `"true"`, and YAML 1.1 booleans (`yes`, `no`) stay strings. [`load`](crate::load) knows no fragment, so `auth:`
//! there stays an unknown field. Sections are YAML only: no env var sets them.

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::LoadError;
use crate::loader::{Loaded, load_inner};
use crate::options::LoadOptions;

/// Root config sections a caller owns: a struct whose fields are the sections.
///
/// Derive `Deserialize` and `JsonSchema` (with `#[serde(deny_unknown_fields)]`),
/// then `impl Configuration for AuthConfig {}`, overriding
/// [`Configuration::validate`] where the schema cannot state a rule. `()`
/// owns no sections.
pub trait Configuration: DeserializeOwned + JsonSchema {
    /// Checks the config must pass beyond its schema: values that depend on
    /// each other, or rules JSON Schema cannot state. Pushes one value-free
    /// `section.key: reason` per problem; never a value.
    ///
    /// Runs in [`Sections::take`], after the schema and serde accepted the
    /// sections. Not reflected in the schema, so prefer a schema rule
    /// (`#[schemars(range(..))]`) where one exists. The default finds none.
    fn validate(&self, errors: &mut Vec<String>) {
        let _ = errors;
    }
}

/// No sections, for a caller without config.
impl Configuration for () {}

/// The root sections `E` owns, as `{"properties": {"<section>": {...}, ...}}`.
///
/// Derived with schemars (draft 2020-12, every subschema inlined), so the
/// loader merges it like the dbmcp schema and renders its errors
/// value-free. `required` is left out: one file may set only some keys, so
/// [`Sections::take`] checks required fields after the merge. `()` gives
/// `{"properties": {}}`.
///
/// # Panics
///
/// Panics when the derive produced a shape the loader cannot read: `$ref`,
/// `anyOf`, `oneOf` or `allOf` (a recursive type, an untagged or documented
/// enum), or an object with fields that accepts unknown keys (a missing
/// `#[serde(deny_unknown_fields)]`).
#[must_use]
pub fn fragment<E: Configuration>() -> Value {
    let root = SchemaSettings::draft2020_12()
        .with(|settings| settings.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<E>();
    let mut properties = root
        .get("properties")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if let Value::Object(sections) = &mut properties {
        for section in sections.values_mut() {
            subschemas(section, &mut flatten);
        }
    }
    serde_json::json!({ "properties": properties })
}

/// Panics on keywords the loader cannot read and on objects open to unknown
/// keys; drops `required`, which [`Sections::take`] checks after the merge.
fn flatten(schema: &mut Map<String, Value>) {
    for keyword in ["$ref", "anyOf", "oneOf", "allOf"] {
        assert!(!schema.contains_key(keyword), "section schema uses {keyword}");
    }
    if schema.get("properties").is_some_and(Value::is_object) {
        assert_eq!(
            schema.get("additionalProperties"),
            Some(&Value::Bool(false)),
            "section object without #[serde(deny_unknown_fields)]"
        );
    }
    schema.shift_remove("required");
}

/// Calls `visit` on `schema` and each subschema in it, never on field names or values.
fn subschemas(schema: &mut Value, visit: &mut impl FnMut(&mut Map<String, Value>)) {
    let Value::Object(map) = schema else {
        return;
    };
    visit(map);
    for keyword in ["properties", "patternProperties"] {
        if let Some(Value::Object(fields)) = map.get_mut(keyword) {
            for field in fields.values_mut() {
                subschemas(field, visit);
            }
        }
    }
    for keyword in ["items", "additionalProperties", "propertyNames", "contains", "not"] {
        if let Some(subschema) = map.get_mut(keyword) {
            subschemas(subschema, visit);
        }
    }
    if let Some(Value::Array(items)) = map.get_mut("prefixItems") {
        for item in items {
            subschemas(item, visit);
        }
    }
}

/// Every caller's root sections, merged over every config file, before each takes its own.
///
/// `Debug` shows the section names only: values may be secrets.
#[derive(Default)]
pub struct Sections(Map<String, Value>);

impl std::fmt::Debug for Sections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl Sections {
    /// Deserializes `E` from the sections its [`fragment`] names, then runs [`Configuration::validate`].
    ///
    /// The loader checked types and unknown keys already, so deserializing
    /// fails only where the serde type is stricter than its schema.
    ///
    /// # Errors
    ///
    /// A value-free reason: a key name at most, never a value; every
    /// [`Configuration::validate`] finding, joined by `; `.
    ///
    /// # Panics
    ///
    /// Panics as [`fragment`] does.
    pub fn take<E: Configuration>(&self) -> Result<E, String> {
        let fragment = fragment::<E>();
        let keys = fragment["properties"].as_object().expect("fragment properties");
        // `()` owns no sections, and unit deserializes from null only.
        let own = if keys.is_empty() {
            Value::Null
        } else {
            Value::Object(
                keys.keys()
                    .filter_map(|key| Some((key.clone(), self.0.get(key)?.clone())))
                    .collect(),
            )
        };
        let config: E =
            serde_json::from_value(own).map_err(|error| format!("invalid settings: {}", value_free(&error)))?;
        let mut errors = Vec::new();
        config.validate(&mut errors);
        if errors.is_empty() {
            Ok(config)
        } else {
            Err(errors.join("; "))
        }
    }
}

/// Loads the dbmcp configuration and every fragment's sections from the same files.
///
/// With no fragments it is [`load`](crate::load) with empty [`Sections`].
///
/// # Errors
///
/// Returns every [`load`](crate::load) error, the sections' schema errors among the settings errors.
///
/// # Panics
///
/// Panics when a fragment has no `properties`, or names a dbmcp section or a
/// section of another fragment.
pub fn load_with(options: &LoadOptions, fragments: &[Value]) -> Result<(Loaded, Sections), LoadError> {
    if fragments.is_empty() {
        return load_inner(options, None).map(|(loaded, _)| (loaded, Sections::default()));
    }
    let fragment = combine(fragments);
    let (loaded, sections) = load_inner(options, Some(&fragment))?;
    Ok((loaded, Sections(sections)))
}

/// Joins `fragments` into one `{"properties": {...}}`; sections must not overlap.
fn combine(fragments: &[Value]) -> Value {
    let mut properties = Map::new();
    for fragment in fragments {
        for (key, property) in fragment["properties"].as_object().expect("fragment properties") {
            assert!(
                properties.insert(key.clone(), property.clone()).is_none(),
                "section {key} is named by two fragments"
            );
        }
    }
    serde_json::json!({ "properties": properties })
}

/// Keeps serde's message only when it names a key, never a value.
fn value_free(error: &serde_json::Error) -> String {
    let message = error.to_string();
    if message.starts_with("missing field") || message.starts_with("unknown field") {
        message.split(", expected").next().unwrap_or_default().to_owned()
    } else {
        "a value does not match its type".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde::Deserialize;
    use tempfile::TempDir;

    use super::*;
    use crate::load;

    /// The `one:` section.
    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct One {
        /// A text.
        one: Option<String>,
    }

    impl Configuration for One {}

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Two {
        two: Option<u8>,
    }

    impl Configuration for Two {
        fn validate(&self, errors: &mut Vec<String>) {
            if self.two == Some(0) {
                errors.push("two: must not be zero".to_owned());
            }
        }
    }

    #[expect(dead_code, reason = "only its derived schema is read")]
    #[derive(Debug, Deserialize, JsonSchema)]
    struct Open {
        open: Option<Inner>,
    }

    #[expect(dead_code, reason = "only its derived schema is read")]
    #[derive(Debug, Deserialize, JsonSchema)]
    struct Inner {
        key: Option<String>,
    }

    impl Configuration for Open {}

    #[expect(dead_code, reason = "only its derived schema is read")]
    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Either {
        either: Option<Choice>,
    }

    #[expect(dead_code, reason = "only its derived schema is read")]
    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(untagged)]
    enum Choice {
        Text(String),
        Number(u8),
    }

    impl Configuration for Either {}

    /// An `auth:` section with nested keys and a list.
    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Auth {
        auth: Option<AuthSection>,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct AuthSection {
        issuer: Option<String>,
        audience: Option<String>,
        groups: Option<Vec<String>>,
    }

    impl Configuration for Auth {}

    /// A section whose fields are required, a float with a range, and a
    /// field named like a schema keyword.
    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Strict {
        strict: Option<StrictSection>,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct StrictSection {
        issuer: String,
        audience: String,
        #[expect(dead_code, reason = "only its schema range is checked")]
        #[serde(default)]
        #[schemars(range(min = 0.5, max = 1.0))]
        ratio: Option<f64>,
        #[expect(dead_code, reason = "only its derived schema is read")]
        #[serde(default)]
        properties: Option<Vec<String>>,
    }

    impl Configuration for Strict {}

    /// A scratch directory holding the config files `files`, in list order.
    fn options(files: &[(&str, &str)]) -> (TempDir, LoadOptions) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut options = LoadOptions {
            working_dir: dir.path().to_path_buf(),
            home: Some(dir.path().join("home")),
            ..LoadOptions::default()
        };
        for (name, text) in files {
            fs::write(dir.path().join(name), text).expect("write config file");
            options.config_files.push(name.into());
        }
        (dir, options)
    }

    fn sections(value: Value) -> Sections {
        let Value::Object(map) = value else {
            unreachable!("an object literal");
        };
        Sections(map)
    }

    #[test]
    fn each_owner_takes_only_its_own_sections() {
        let sections = sections(serde_json::json!({ "one": "a", "two": 2 }));
        assert_eq!(sections.take::<One>().expect("one").one.as_deref(), Some("a"));
        assert_eq!(sections.take::<Two>().expect("two").two, Some(2));
    }

    #[test]
    fn take_errors_are_value_free() {
        let error = sections(serde_json::json!({ "two": "s3cret" }))
            .take::<Two>()
            .expect_err("a string is no u8");
        assert_eq!(error, "invalid settings: a value does not match its type");
    }

    #[test]
    fn take_runs_validate() {
        let error = sections(serde_json::json!({ "two": 0 }))
            .take::<Two>()
            .expect_err("zero is refused");
        assert_eq!(error, "two: must not be zero");
    }

    #[test]
    fn fragments_are_flat_and_closed() {
        assert_eq!(
            fragment::<One>(),
            serde_json::json!({ "properties": { "one": { "description": "A text.", "type": ["string", "null"] } } })
        );
    }

    #[test]
    fn unit_owns_no_sections() {
        assert_eq!(fragment::<()>(), serde_json::json!({ "properties": {} }));
        sections(serde_json::json!({ "one": "a" }))
            .take::<()>()
            .expect("unit takes nothing");
    }

    #[test]
    #[should_panic(expected = "section object without #[serde(deny_unknown_fields)]")]
    fn open_objects_panic() {
        let _ = fragment::<Open>();
    }

    #[test]
    #[should_panic(expected = "section schema uses anyOf")]
    fn alternatives_panic() {
        let _ = fragment::<Either>();
    }

    #[test]
    fn fragments_combine() {
        assert_eq!(
            combine(&[fragment::<One>(), fragment::<Two>()])["properties"]
                .as_object()
                .expect("properties")
                .keys()
                .collect::<Vec<_>>(),
            ["one", "two"]
        );
    }

    #[test]
    #[should_panic(expected = "section one is named by two fragments")]
    fn overlapping_sections_panic() {
        combine(&[fragment::<One>(), fragment::<One>()]);
    }

    #[test]
    fn sections_merge_over_every_file() {
        let (_dir, mut options) = options(&[
            ("a.yaml", "auth:\n  issuer: a\n  audience: a\n  groups: [x, y]\n"),
            (
                "b.yaml",
                "auth:\n  issuer: null\n  audience: ${AUDIENCE}\n  groups: [z]\n",
            ),
        ]);
        options.environment.insert("AUDIENCE".into(), "b".into());
        let (_, sections) = load_with(&options, &[fragment::<Auth>()]).expect("loads");
        let auth = sections.take::<Auth>().expect("auth").auth.expect("auth: is set");
        assert_eq!(auth.issuer.as_deref(), Some("a"), "null is a no-op");
        assert_eq!(auth.audience.as_deref(), Some("b"), "later file wins, interpolated");
        assert_eq!(auth.groups, Some(vec!["z".to_owned()]), "lists replace");
    }

    #[test]
    fn section_errors_are_value_free() {
        let (_dir, options) = options(&[("dbmcp.yaml", "auth:\n  issuer: [s3cret]\n  isuser: s3cret\n")]);
        let error = load_with(&options, &[fragment::<Auth>()])
            .expect_err("bad sections fail")
            .to_string();
        assert!(error.contains("auth.issuer: expected string"), "{error}");
        assert!(error.contains("auth.isuser: unknown field"), "{error}");
        assert!(!error.contains("s3cret"), "{error}");
    }

    #[test]
    fn load_knows_no_sections() {
        let (_dir, options) = options(&[("dbmcp.yaml", "auth:\n  issuer: a\n")]);
        let error = load(&options).expect_err("auth: is unknown").to_string();
        assert!(error.contains("auth: unknown field"), "{error}");
    }

    #[test]
    fn without_fragments_sections_are_empty() {
        let (_dir, options) = options(&[]);
        let (_, sections) = load_with(&options, &[]).expect("loads");
        assert!(sections.take::<Auth>().expect("nothing set").auth.is_none());
    }

    #[test]
    #[should_panic(expected = "section http shadows a dbmcp section")]
    fn shadowing_a_dbmcp_section_panics() {
        let (_dir, options) = options(&[("dbmcp.yaml", "")]);
        let _ = load_with(&options, &[serde_json::json!({ "properties": { "http": {} } })]);
    }

    #[test]
    fn required_fields_may_come_from_different_files() {
        let (_dir, options) = options(&[
            ("a.yaml", "strict:\n  issuer: a\n  audience: a\n"),
            ("b.yaml", "strict:\n  audience: b\n"),
        ]);
        let (_, sections) = load_with(&options, &[fragment::<Strict>()]).expect("loads");
        let strict = sections
            .take::<Strict>()
            .expect("strict")
            .strict
            .expect("strict: is set");
        assert_eq!((strict.issuer.as_str(), strict.audience.as_str()), ("a", "b"));
    }

    #[test]
    fn a_required_field_missing_after_the_merge_is_refused_by_take() {
        let (_dir, options) = options(&[("a.yaml", "strict:\n  issuer: a\n")]);
        let (_, sections) = load_with(&options, &[fragment::<Strict>()]).expect("loads");
        let error = sections.take::<Strict>().expect_err("audience is missing");
        assert_eq!(error, "invalid settings: missing field `audience`");
    }

    #[test]
    fn floats_are_checked_by_their_range() {
        let ratio = |ratio: &str| {
            let yaml = format!("strict:\n  issuer: a\n  audience: a\n  ratio: {ratio}\n");
            let (_dir, options) = options(&[("dbmcp.yaml", &yaml)]);
            load_with(&options, &[fragment::<Strict>()])
                .map(drop)
                .map_err(|error| error.to_string())
        };
        ratio("0.9").expect("in range");
        let error = ratio("50.0").expect_err("above the maximum");
        assert!(
            error.contains("strict.ratio: does not match the config schema (maximum)"),
            "{error}"
        );
    }

    #[test]
    fn tagged_values_in_sections_are_refused() {
        let (_dir, options) = options(&[
            ("a.yaml", "auth:\n  issuer: a\n"),
            ("b.yaml", "auth:\n  issuer: !reset\n  groups: [!x y]\n"),
        ]);
        let error = load_with(&options, &[fragment::<Auth>()])
            .expect_err("tags are refused")
            .to_string();
        assert!(
            error.contains("auth.issuer: YAML tag !reset is not supported"),
            "{error}"
        );
        assert!(error.contains("auth.groups.0: YAML tag !x is not supported"), "{error}");
    }

    #[test]
    fn fields_named_like_schema_keywords_are_fields() {
        let fragment = fragment::<Strict>();
        let fields = &fragment["properties"]["strict"]["properties"];
        assert!(fields["properties"].is_object(), "{fragment}");
        assert!(fragment["properties"]["strict"].get("required").is_none(), "{fragment}");
    }

    #[test]
    fn debug_shows_section_names_only() {
        let sections = sections(serde_json::json!({ "auth": { "secret": "s3cret" } }));
        assert_eq!(format!("{sections:?}"), r#"{"auth"}"#);
    }
}
