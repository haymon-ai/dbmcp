//! Root config sections a caller owns, beside the dbmcp settings.
//!
//! YAML only; `${}` yields text, so only string fields interpolate.

use std::collections::BTreeSet;

use dbmcp_types::Config;
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::LoadError;
use crate::loader::{Loaded, load_inner};
use crate::options::LoadOptions;
use crate::schema;

/// Root sections a caller owns: a struct whose fields are the sections.
///
/// Derive `Deserialize` and `JsonSchema` with `#[serde(deny_unknown_fields)]`.
pub trait Configuration: DeserializeOwned + JsonSchema {
    /// Checks rules the schema cannot state; pushes one value-free `section.key: reason` per problem.
    ///
    /// Runs in [`Sections::take`]. The default finds none.
    fn validate(&self, errors: &mut Vec<String>) {
        let _ = errors;
    }

    /// As [`Configuration::validate`], for rules that read the dbmcp config `global`.
    ///
    /// Runs in [`Sections::take`], after `validate`, with the config the
    /// sections are loaded with. `global.sources` holds only valid entries: a
    /// broken entry a start or a hotreload leaves out is absent, and a
    /// catalog's sources are never in it. The default finds none.
    fn validate_with(&self, global: &Config, errors: &mut Vec<String>) {
        let _ = (global, errors);
    }
}

/// No sections, for a caller without config.
impl Configuration for () {}

/// The root sections `E` owns, as `{"properties": {...}}`.
///
/// Leaves out `required`: one file may set only some keys, so
/// [`Sections::take`] checks required fields after the merge. A mapping
/// section refuses null, which the loader would drop as unset.
///
/// # Panics
///
/// Panics on `$ref`, `anyOf`, `oneOf` or `allOf`, or on an object without
/// `#[serde(deny_unknown_fields)]`.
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
            subschemas(section, &mut check_section);
            if section["type"] == serde_json::json!(["object", "null"]) {
                section["type"] = Value::from("object");
            }
        }
    }
    serde_json::json!({ "properties": properties })
}

/// Panics on shapes the loader cannot read; drops `required`.
fn check_section(schema: &mut Map<String, Value>) {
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

/// Every caller's root sections, merged over every config file.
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
    /// The names of the sections that differ from `other`, sorted.
    #[must_use]
    pub fn changed(&self, other: &Self) -> Vec<String> {
        let names: BTreeSet<&String> = self.0.keys().chain(other.0.keys()).collect();
        names
            .into_iter()
            .filter(|name| self.0.get(*name) != other.0.get(*name))
            .cloned()
            .collect()
    }

    /// Makes section `name` what it is in `other`, unset included.
    pub fn replace(&mut self, name: &str, other: &Self) {
        match other.0.get(name) {
            Some(section) => self.0.insert(name.to_owned(), section.clone()),
            None => self.0.shift_remove(name),
        };
    }

    /// Deserializes `E` from its sections, then runs its checks against `global`.
    ///
    /// The checks are [`Configuration::validate`], then [`Configuration::validate_with`].
    ///
    /// # Errors
    ///
    /// A value-free reason led by `E`'s section names, or every finding of
    /// both checks joined by `; `.
    ///
    /// # Panics
    ///
    /// Panics as [`fragment`] does.
    pub fn take<E: Configuration>(&self, global: &Config) -> Result<E, String> {
        let fragment = fragment::<E>();
        let keys = fragment["properties"].as_object().expect("fragment properties");
        // `()` deserializes from null only.
        let own = if keys.is_empty() {
            Value::Null
        } else {
            Value::Object(
                keys.keys()
                    .filter_map(|key| Some((key.clone(), self.0.get(key)?.clone())))
                    .collect(),
            )
        };
        let config: E = serde_json::from_value(own).map_err(|error| {
            let names = keys.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
            let message = error.to_string();
            // A missing field names a key, never a value.
            if message.starts_with("missing field") {
                format!("{names}: {message}")
            } else {
                format!("{names}: a value does not match its type")
            }
        })?;
        let mut errors = Vec::new();
        config.validate(&mut errors);
        config.validate_with(global, &mut errors);
        if errors.is_empty() {
            Ok(config)
        } else {
            Err(errors.join("; "))
        }
    }
}

/// Loads the dbmcp configuration and every fragment's sections from the same files.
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
    let (loaded, sections) = load_inner(options, &schema::compile(&combine(fragments)))?;
    Ok((loaded, Sections(sections)))
}

/// Joins the sections of `fragments`; they must not overlap.
pub(crate) fn combine(fragments: &[Value]) -> Map<String, Value> {
    let mut sections = Map::new();
    for fragment in fragments {
        for (key, property) in fragment["properties"].as_object().expect("fragment properties") {
            assert!(
                sections.insert(key.clone(), property.clone()).is_none(),
                "section {key} is named by two fragments"
            );
        }
    }
    sections
}

#[cfg(test)]
mod tests {
    use std::fs;

    use dbmcp_types::Transport;
    use serde::Deserialize;
    use tempfile::TempDir;

    use super::*;
    use crate::load;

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

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Hook {
        hook: Option<u8>,
    }

    impl Configuration for Hook {
        fn validate(&self, errors: &mut Vec<String>) {
            if self.hook == Some(0) {
                errors.push("hook: must not be zero".to_owned());
            }
        }

        fn validate_with(&self, global: &Config, errors: &mut Vec<String>) {
            if self.hook.is_some() && global.transport != Transport::Http {
                errors.push("hook: needs transport: http".to_owned());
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

    /// Required fields, a ranged float, and a field named `properties`.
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

    /// The dbmcp config that `yaml` loads to.
    fn loaded(yaml: &str) -> Config {
        let (_dir, options) = options(&[("dbmcp.yaml", yaml)]);
        load(&options).expect("loads").config
    }

    fn global() -> Config {
        loaded("")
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
        assert_eq!(sections.take::<One>(&global()).expect("one").one.as_deref(), Some("a"));
        assert_eq!(sections.take::<Two>(&global()).expect("two").two, Some(2));
    }

    #[test]
    fn changed_names_edited_added_and_removed_sections() {
        let old = sections(serde_json::json!({ "same": { "a": 1, "b": 2 }, "edited": 1, "removed": 1 }));
        let new = sections(serde_json::json!({ "edited": 2, "added": 1, "same": { "b": 2, "a": 1 } }));
        assert_eq!(new.changed(&old), ["added", "edited", "removed"]);
        assert!(new.changed(&new).is_empty());
    }

    #[test]
    fn take_errors_are_value_free() {
        let error = sections(serde_json::json!({ "two": "s3cret" }))
            .take::<Two>(&global())
            .expect_err("a string is no u8");
        assert_eq!(error, "two: a value does not match its type");
    }

    #[test]
    fn take_runs_validate() {
        let error = sections(serde_json::json!({ "two": 0 }))
            .take::<Two>(&global())
            .expect_err("zero is refused");
        assert_eq!(error, "two: must not be zero");
    }

    #[test]
    fn take_runs_validate_with_on_the_global_config() {
        let (stdio, http) = (global(), loaded("transport: http\n"));
        let zero = sections(serde_json::json!({ "hook": 0 }));

        assert_eq!(
            zero.take::<Hook>(&stdio).expect_err("both refuse"),
            "hook: must not be zero; hook: needs transport: http"
        );
        assert_eq!(zero.take::<Hook>(&http).expect_err("zero"), "hook: must not be zero");
        let one = sections(serde_json::json!({ "hook": 1 }));
        assert_eq!(one.take::<Hook>(&http).expect("http serves it").hook, Some(1));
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
            .take::<()>(&global())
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
            combine(&[fragment::<One>(), fragment::<Two>()])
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
        let auth = sections
            .take::<Auth>(&global())
            .expect("auth")
            .auth
            .expect("auth: is set");
        assert_eq!(auth.issuer.as_deref(), Some("a"), "null is a no-op");
        assert_eq!(auth.audience.as_deref(), Some("b"), "later file wins, interpolated");
        assert_eq!(auth.groups, Some(vec!["z".to_owned()]), "lists replace");
    }

    #[test]
    fn a_null_mapping_section_is_refused_where_it_is_written() {
        for (null, column) in [("auth:\n", 5), ("auth: null\n", 7), ("auth: ~\n", 7)] {
            let (_dir, options) = options(&[("a.yaml", "auth:\n  issuer: a\n"), ("b.yaml", null)]);
            let error = load_with(&options, &[fragment::<Auth>()])
                .expect_err("null is no mapping")
                .to_string();
            assert!(
                error.contains(&format!(
                    "b.yaml:1:{column}: auth: expected mapping, found null; write `auth: {{}}`"
                )),
                "{null:?}: {error}"
            );
        }
    }

    #[test]
    fn an_empty_mapping_section_is_set() {
        let (_dir, options) = options(&[("dbmcp.yaml", "auth: {}\n")]);
        let (_, sections) = load_with(&options, &[fragment::<Auth>()]).expect("loads");
        assert!(sections.take::<Auth>(&global()).expect("auth").auth.is_some());
    }

    #[test]
    fn a_null_section_that_is_no_mapping_is_unset() {
        let (_dir, options) = options(&[("a.yaml", "one: a\n"), ("b.yaml", "one:\n")]);
        let (_, sections) = load_with(&options, &[fragment::<One>()]).expect("loads");
        assert_eq!(sections.take::<One>(&global()).expect("one").one.as_deref(), Some("a"));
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
        assert!(sections.take::<Auth>(&global()).expect("nothing set").auth.is_none());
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
            .take::<Strict>(&global())
            .expect("strict")
            .strict
            .expect("strict: is set");
        assert_eq!((strict.issuer.as_str(), strict.audience.as_str()), ("a", "b"));
    }

    #[test]
    fn a_required_field_missing_after_the_merge_is_refused_by_take() {
        let (_dir, options) = options(&[("a.yaml", "strict:\n  issuer: a\n")]);
        let (_, sections) = load_with(&options, &[fragment::<Strict>()]).expect("loads");
        let error = sections.take::<Strict>(&global()).expect_err("audience is missing");
        assert_eq!(error, "strict: missing field `audience`");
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
            error.contains("auth.issuer: YAML tag; quote text that starts with !"),
            "{error}"
        );
        assert!(
            error.contains("auth.groups.0: YAML tag; quote text that starts with !"),
            "{error}"
        );
    }

    #[test]
    fn fields_named_like_schema_keywords_are_fields() {
        let fragment = fragment::<Strict>();
        let fields = &fragment["properties"]["strict"]["properties"];
        assert!(fields["properties"].is_object(), "{fragment}");
        assert!(fragment["properties"]["strict"].get("required").is_none(), "{fragment}");
    }

    #[test]
    fn a_replaced_section_no_longer_differs() {
        let mut running = sections(serde_json::json!({ "auth": 1, "audit": 1, "rbac": 1 }));
        let loaded = sections(serde_json::json!({ "auth": 2, "rbac": 2, "console": 2 }));

        for name in ["auth", "audit", "console"] {
            running.replace(name, &loaded);
        }

        assert_eq!(running.changed(&loaded), ["rbac"]);
    }

    #[test]
    fn debug_shows_section_names_only() {
        let sections = sections(serde_json::json!({ "auth": { "secret": "s3cret" } }));
        assert_eq!(format!("{sections:?}"), r#"{"auth"}"#);
    }
}
