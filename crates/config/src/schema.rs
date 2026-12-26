//! The config schema: the JSON Schema every config file is validated against.
//!
//! The schema is hand-written in `assets/dbmcp.schema.json` and embedded in
//! the binary. Editors use all of it; the loader uses only its structure.
//! [`compile`] strips the value keywords (`type`, `enum`, `minimum`,
//! `maximum`, `minLength`, `items`, `additionalProperties`, `propertyNames`)
//! from every setting, then checks the file's keys and
//! the shape of the root and each section, `sources:` entries included.
//! Setting values are checked by their [`Kind`] instead, entry ids by the loader. Errors are rendered here, value-free; `boon`'s own
//! messages echo values and are never shown. A caller's sections
//! ([`crate::sections`]) keep their value keywords. [`schema`] exports all
//! of it, with a caller's sections, for a build's own editor schema.
//!
//! [`Kind`]: crate::registry::Kind

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use boon::{Compiler, ErrorKind, InstanceToken, SchemaIndex, Schemas, Type, Types, ValidationError};
use serde_json::{Map, Value};
use url::Url;

use crate::error::InputError;
use crate::node::{Node, SpannedNode};
use crate::registry::{SETTINGS, unsupported_tag};
use crate::sections::combine;
use crate::source::Source;

/// The schema's `$id`, also where editors fetch it from.
pub(crate) const URL: &str =
    "https://raw.githubusercontent.com/haymon-ai/dbmcp/master/crates/config/assets/dbmcp.schema.json";

/// The schema text.
pub(crate) const SCHEMA: &str = include_str!("../assets/dbmcp.schema.json");

/// Keywords that check a setting's value; [`Kind`](crate::registry::Kind) owns these rules.
///
/// `additionalProperties` is a value keyword only on a leaf (the `privacy.rules`
/// map); on a section it is structure, and sections are never stripped.
const VALUE_KEYWORDS: [&str; 8] = [
    "type",
    "enum",
    "minimum",
    "maximum",
    "minLength",
    "items",
    "additionalProperties",
    "propertyNames",
];

/// Validates the structure of the config file at `file` against `schema`.
///
/// Returns one error per unknown key, at the key, and per root or section
/// that is not a mapping or null, or carries an unsupported YAML tag, at its
/// value. Tags on settings are rejected by their [`Kind`] instead; tags in a
/// caller's sections here. Empty when valid.
pub(crate) fn validate(root: &SpannedNode, file: &Path, schema: &Compiled) -> Vec<InputError> {
    let mut errors = Vec::new();
    if let Err(error) = schema.schemas.validate(&to_json(&root.value), schema.index) {
        collect(&error, root, file, &mut errors);
    }
    if let Node::Map(entries) = &root.value {
        for section in &schema.sections {
            if let Some((_, node)) = entries.get(section.as_str()) {
                tagged(node, section.clone(), file, &mut errors);
            }
        }
    }
    errors
}

/// Reports tagged values inside a caller's section, unless the schema already did.
///
/// The schema sees a tagged value as its tag, which a string field accepts.
fn tagged(node: &SpannedNode, path: String, file: &Path, errors: &mut Vec<InputError>) {
    match &node.value {
        Node::Unsupported(tag) if !errors.iter().any(|error| error.path == path) => {
            errors.push(file_error(file, node.referenced, path, unsupported_tag(tag)));
        }
        Node::Map(entries) => {
            for (key, (_, child)) in entries {
                tagged(child, format!("{path}.{key}"), file, errors);
            }
        }
        Node::Seq(items) => {
            for (index, item) in items.iter().enumerate() {
                tagged(item, format!("{path}.{index}"), file, errors);
            }
        }
        _ => {}
    }
}

/// An error at `location` in `file`.
fn file_error(file: &Path, location: serde_saphyr::Location, path: String, reason: String) -> InputError {
    InputError {
        from: Source::File {
            path: file.to_path_buf(),
            line: location.line(),
            column: location.column(),
        },
        path,
        reason,
    }
}

/// The full config schema for editors, under the caller's `id` and `title`.
///
/// For a build that plugs in extensions: its config files hold their sections
/// too, so the published schema must name them. The embedded schema keeps
/// every key in place, value keywords included; `$id` becomes `id`, `title`
/// becomes `title`, and the sections of `fragments` (each from
/// [`fragment`](crate::fragment)) follow the dbmcp sections, in order. The
/// root stays closed, so an editor flags any other key.
///
/// # Panics
///
/// Panics when `id` is not an absolute `http` or `https` URI, has a fragment,
/// whitespace or a control character, when a fragment has no `properties`, or
/// names a dbmcp section or a section of another fragment.
#[must_use]
pub fn schema(id: &str, title: &str, fragments: &[Value]) -> Value {
    let url = Url::parse(id).expect("schema id must be an absolute URI");
    assert!(
        matches!(url.scheme(), "http" | "https"),
        "schema id must be an http or https URI"
    );
    assert!(url.fragment().is_none(), "schema id must not have a fragment");
    // `Url::parse` trims and drops these, so the parsed URL is not the `id` written below.
    assert!(
        !id.contains(|c: char| c.is_whitespace() || c.is_control()),
        "schema id must not have whitespace or control characters"
    );
    let mut document: Value = serde_json::from_str(SCHEMA).expect("embedded schema is valid JSON");
    document["$id"] = Value::from(id);
    document["title"] = Value::from(title);
    add_sections(&mut document, &combine(fragments));
    document
}

/// The config schema compiled for validation, with a caller's root sections.
pub(crate) struct Compiled {
    schemas: Schemas,
    index: SchemaIndex,
    /// The caller's root sections; empty for the dbmcp schema alone.
    pub(crate) sections: Vec<String>,
}

/// The dbmcp schema alone, compiled on first use.
pub(crate) static CORE: LazyLock<Compiled> = LazyLock::new(|| compile(&Map::new()));

/// Compiles the embedded schema without its value keywords, plus `sections`.
///
/// `sections` are a caller's root properties, value keywords kept.
///
/// # Panics
///
/// Panics when a section shadows a dbmcp section.
pub(crate) fn compile(sections: &Map<String, Value>) -> Compiled {
    let mut document: Value = serde_json::from_str(SCHEMA).expect("embedded schema is valid JSON");
    strip_values(&mut document);
    add_sections(&mut document, sections);
    let mut compiler = Compiler::new();
    compiler.add_resource(URL, document).expect("schema URL is absolute");
    let mut schemas = Schemas::new();
    let index = compiler.compile(URL, &mut schemas).expect("config schema compiles");
    Compiled {
        schemas,
        index,
        sections: sections.keys().cloned().collect(),
    }
}

/// Appends `sections` to the root properties of `document`.
///
/// # Panics
///
/// Panics when a section shadows a dbmcp section.
fn add_sections(document: &mut Value, sections: &Map<String, Value>) {
    let properties = document["properties"].as_object_mut().expect("root properties");
    for (key, property) in sections {
        assert!(!properties.contains_key(key), "section {key} shadows a dbmcp section");
        properties.insert(key.clone(), property.clone());
    }
}

/// Removes [`VALUE_KEYWORDS`] from every leaf property: one without `properties`.
///
/// `sources` entries are stripped too; ids are checked by the loader.
fn strip_values(schema: &mut Value) {
    let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    for (key, property) in properties.iter_mut() {
        if property.get("properties").is_some() {
            strip_values(property);
        } else if key == "sources"
            && let Some(entry) = property.get_mut("additionalProperties")
        {
            strip_values(entry);
            if let Some(property) = property.as_object_mut() {
                property.shift_remove("propertyNames");
            }
        } else if let Some(property) = property.as_object_mut() {
            for keyword in VALUE_KEYWORDS {
                property.shift_remove(keyword);
            }
        }
    }
}

/// Converts the YAML tree to JSON; an unsupported tag stands in as its tag text.
pub(crate) fn to_json(node: &Node) -> Value {
    match node {
        Node::Null => Value::Null,
        Node::Unsupported(tag) => Value::String(tag.clone()),
        Node::Bool(value) => Value::Bool(*value),
        Node::Int(value) => Value::from(*value),
        Node::UInt(value) => Value::from(*value),
        Node::Float(value) => Value::from(*value),
        Node::Str(value) => Value::String(value.clone()),
        Node::Seq(items) => Value::Array(items.iter().map(|item| to_json(&item.value)).collect()),
        Node::Map(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, (_, value))| (key.clone(), to_json(&value.value)))
                .collect::<Map<_, _>>(),
        ),
    }
}

/// Walks `error` down to its leaves and records one error per leaf.
fn collect(error: &ValidationError<'_, '_>, root: &SpannedNode, file: &Path, errors: &mut Vec<InputError>) {
    if !error.causes.is_empty() {
        for cause in &error.causes {
            collect(cause, root, file, errors);
        }
        return;
    }
    let mut node = root;
    let mut owned: Vec<String> = Vec::new();
    for token in &error.instance_location.tokens {
        let child = match (&node.value, token) {
            (Node::Map(entries), InstanceToken::Prop(key)) => {
                owned.push(key.to_string());
                entries.get(key.as_ref()).map(|(_, value)| value)
            }
            // Only a caller's sections keep `items`.
            (Node::Seq(items), InstanceToken::Item(index)) => {
                owned.push(index.to_string());
                items.get(*index)
            }
            _ => None,
        };
        node = child.expect("instance location points into a mapping");
    }
    let keys: Vec<&str> = owned.iter().map(String::as_str).collect();
    let mut push = |location, path, reason| errors.push(file_error(file, location, path, reason));
    match &error.kind {
        ErrorKind::AdditionalProperties { got } => {
            let Node::Map(entries) = &node.value else {
                unreachable!("additionalProperties applies to mappings");
            };
            let expected = expected_keys(&keys);
            // A caller's sections are not in the setting table.
            let reason = if expected.is_empty() {
                "unknown field".to_owned()
            } else {
                format!("unknown field; expected one of {}", expected.join(", "))
            };
            for key in got {
                let (location, _) = entries[key.as_ref()];
                let child = keys.iter().copied().chain([key.as_ref()]).collect::<Vec<_>>().join(".");
                push(location, child, reason.clone());
            }
        }
        // A root-only setting inside a `sources:` entry.
        ErrorKind::FalseSchema => push(node.referenced, keys.join("."), "allowed at the root only".to_owned()),
        kind => {
            let path = if keys.is_empty() {
                "<root>".to_owned()
            } else {
                keys.join(".")
            };
            push(node.referenced, path, reason(kind, &node.value));
        }
    }
}

/// Renders a value-free reason for a violation of `kind` by `value`.
fn reason(kind: &ErrorKind<'_, '_>, value: &Node) -> String {
    if let Node::Unsupported(tag) = value {
        return unsupported_tag(tag);
    }
    match kind {
        ErrorKind::Type { want, .. } => format!("expected {}, found {}", expected_types(*want), value.kind()),
        // Only `sources` sets a minimum.
        ErrorKind::MinProperties { .. } => "must list at least one source".to_owned(),
        kind => {
            let keyword = kind
                .keyword_path()
                .map_or_else(|| "schema".to_owned(), |path| path.keyword.to_owned());
            format!("does not match the config schema ({keyword})")
        }
    }
}

/// Names the expected YAML types for a type error, leaving out `null`.
fn expected_types(want: Types) -> String {
    let names: Vec<&str> = want
        .iter()
        .filter_map(|t| match t {
            Type::Null => None,
            Type::Boolean => Some("boolean"),
            Type::Number => Some("number"),
            Type::Integer => Some("integer"),
            Type::String => Some("string"),
            Type::Array => Some("sequence"),
            Type::Object => Some("mapping"),
        })
        .collect();
    names.join(" or ")
}

/// Lists the keys accepted inside the mapping at `keys`, in setting order.
fn expected_keys(keys: &[&str]) -> Vec<&'static str> {
    let entry = match keys {
        ["sources", _, rest @ ..] => Some(rest),
        _ => None,
    };
    let mut seen = HashSet::new();
    let mut expected: Vec<&'static str> = SETTINGS
        .iter()
        .filter(|setting| entry.is_none() || setting.per_source())
        .filter_map(|setting| {
            let mut segments = setting.path.split('.');
            entry
                .unwrap_or(keys)
                .iter()
                .all(|key| segments.next() == Some(key))
                .then(|| segments.next())?
        })
        .filter(|key| seen.insert(*key))
        .collect();
    if keys.is_empty() {
        expected.push("sources");
    }
    expected
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::node;
    use crate::registry::{self, Kind};

    pub(crate) fn document() -> Value {
        serde_json::from_str(SCHEMA).expect("valid JSON")
    }

    /// Returns the property schema for a dotted `path`.
    pub(crate) fn property<'a>(document: &'a Value, path: &str) -> Option<&'a Value> {
        path.split('.')
            .try_fold(document, |schema, key| schema.get("properties")?.get(key))
    }

    fn types(schema: &Value) -> Vec<&str> {
        schema["type"]
            .as_array()
            .expect("type is an array")
            .iter()
            .filter_map(Value::as_str)
            .collect()
    }

    /// Collects the dotted path of every leaf property.
    fn leaves(schema: &Value, prefix: &str, out: &mut Vec<String>) {
        let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
            out.push(prefix.to_owned());
            return;
        };
        for (key, child) in properties {
            // `sources` holds entries of the root sections, not settings of its own.
            if prefix.is_empty() && key == "sources" {
                continue;
            }
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            leaves(child, &path, out);
        }
    }

    /// The schema `enum` for `choices`: every name, then `null` for unset.
    fn nullable(choices: &[&str]) -> Value {
        choices
            .iter()
            .map(|name| Value::from(*name))
            .chain([Value::Null])
            .collect()
    }

    #[test]
    fn schema_matches_the_setting_table() {
        let document = document();
        let mut paths = Vec::new();
        leaves(&document, "", &mut paths);
        let settings: Vec<&str> = SETTINGS.iter().map(|s| s.path).collect();
        assert_eq!(paths.len(), settings.len(), "schema leaves: {paths:?}");
        for setting in SETTINGS {
            let schema = property(&document, setting.path).unwrap_or_else(|| panic!("{} missing", setting.path));
            let path = setting.path;
            match setting.kind {
                Kind::Text | Kind::Path { .. } => assert_eq!(types(schema), ["string", "null"], "{path}"),
                Kind::Bool => assert_eq!(types(schema), ["boolean", "string", "null"], "{path}"),
                Kind::Int { min, max } => {
                    assert_eq!(types(schema), ["integer", "string", "null"], "{path}");
                    assert_eq!(schema["minimum"], Value::from(min), "{path}");
                    let maximum = (max != u64::MAX).then(|| Value::from(max));
                    assert_eq!(schema.get("maximum"), maximum.as_ref(), "{path}");
                }
                Kind::Enum { choices } => {
                    assert_eq!(types(schema), ["string", "null"], "{path}");
                    assert_eq!(schema["enum"], nullable(choices), "{path}");
                }
                Kind::List { choices } => {
                    assert_eq!(types(schema), ["string", "array", "null"], "{path}");
                    assert_eq!(schema["items"]["type"], "string", "{path}");
                    let names = choices.map(|choices| choices.iter().map(|name| Value::from(*name)).collect());
                    assert_eq!(schema["items"].get("enum"), names.as_ref(), "{path}");
                }
                Kind::Map => {
                    assert_eq!(types(schema), ["object", "string", "null"], "{path}");
                    assert_eq!(schema["additionalProperties"]["type"], "string", "{path}");
                }
                Kind::Rules => {
                    assert_eq!(types(schema), ["object", "null"], "{path}");
                    let rule = &schema["additionalProperties"];
                    assert_eq!(rule["required"], serde_json::json!(["columns", "entity"]), "{path}");
                    assert_eq!(
                        rule["properties"]["operator"]["enum"],
                        nullable(&registry::PRIVACY_OPERATOR_NAMES),
                        "{path}"
                    );
                }
            }
        }
    }

    #[test]
    fn sections_are_strict_and_nullable() {
        let document = document();
        for section in std::iter::once(&document)
            .chain(["database", "http", "privacy", "ssh"].map(|key| &document["properties"][key]))
        {
            assert_eq!(section["additionalProperties"], false);
            assert_eq!(types(section), ["object", "null"]);
        }
    }

    #[test]
    fn schema_id_is_the_published_url() {
        assert_eq!(document()["$id"], URL);
    }

    /// Collects every keyword used by the schema at any depth.
    fn keywords(schema: &Value, out: &mut HashSet<String>) {
        let Some(object) = schema.as_object() else {
            return;
        };
        for (keyword, value) in object {
            out.insert(keyword.clone());
            match keyword.as_str() {
                "properties" => {
                    for child in value.as_object().expect("properties is an object").values() {
                        keywords(child, out);
                    }
                }
                "items" | "additionalProperties" => keywords(value, out),
                _ => {}
            }
        }
    }

    #[test]
    fn stripped_schema_keeps_only_keywords_with_a_rendered_reason() {
        // `type`, `additionalProperties` and `minProperties` have their own
        // reason in `reason` / `collect`; the rest are annotations and applicators.
        const STRUCTURAL: &[&str] = &[
            "type",
            "additionalProperties",
            "minProperties",
            "properties",
            "$ref",
            "$schema",
            "$id",
            "title",
            "description",
            "default",
        ];
        let mut document = document();
        strip_values(&mut document);
        let mut used = HashSet::new();
        keywords(&document, &mut used);
        let unmapped: Vec<&String> = used.iter().filter(|k| !STRUCTURAL.contains(&k.as_str())).collect();
        assert!(unmapped.is_empty(), "add a reason for {unmapped:?}");
    }

    #[test]
    fn defaults_validate_against_the_full_schema() {
        let document = document();
        let mut compiler = Compiler::new();
        compiler.add_resource(URL, document.clone()).expect("absolute");
        let mut schemas = Schemas::new();
        let index = compiler.compile(URL, &mut schemas).expect("compiles");
        for setting in SETTINGS {
            let Some(default) = property(&document, setting.path).and_then(|s| s.get("default")) else {
                continue;
            };
            // Nest the default under its keys and validate it as a whole file.
            let instance = setting
                .path
                .rsplit('.')
                .fold(default.clone(), |value, key| serde_json::json!({ key: value }));
            assert!(schemas.validate(&instance, index).is_ok(), "{}", setting.path);
        }
    }

    fn check(yaml: &str) -> Vec<String> {
        let root = node::parse(yaml).expect("valid yaml");
        let mut errors: Vec<String> = validate(&root, Path::new("f.yaml"), &CORE)
            .iter()
            .map(ToString::to_string)
            .collect();
        errors.sort();
        errors
    }

    #[test]
    fn section_errors_inside_list_items_are_located() {
        let sections = serde_json::json!({ "ext": {
            "type": "object",
            "properties": { "items": { "type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "properties": { "name": { "type": "array" } },
            } } },
        } });
        let root = node::parse("ext:\n  items:\n    - name: s3cret\n      nmae: x\n").expect("valid yaml");
        let mut errors: Vec<String> = validate(
            &root,
            Path::new("f.yaml"),
            &compile(sections.as_object().expect("an object")),
        )
        .iter()
        .map(ToString::to_string)
        .collect();
        errors.sort();
        assert_eq!(
            errors,
            [
                "f.yaml:3:13: ext.items.0.name: expected sequence, found string",
                "f.yaml:4:7: ext.items.0.nmae: unknown field",
            ]
        );
    }

    #[test]
    fn unknown_keys_point_at_the_key() {
        assert_eq!(
            check("database:\n  hots: s3cret\nextra: 1\n"),
            [
                "f.yaml:2:3: database.hots: unknown field; expected one of backend, host, port, user, password, \
                 name, charset, ssl, ssl_ca, ssl_cert, ssl_key, ssl_verify_cert, readonly, max_pool_size, \
                 connection_timeout, query_timeout, max_query_timeout, page_size, max_cell_chars, max_response_chars",
                "f.yaml:3:1: extra: unknown field; expected one of transport, log_level, hotreload, database, http, privacy, ssh, \
                 telemetry, sources",
            ]
        );
    }

    #[test]
    fn sources_entries_hold_source_privacy_and_ssh() {
        assert!(
            check(
                "sources:\n  sales:\n    database:\n      host: a\n    privacy:\n      mode: rules\n    ssh:\n      host: b\n  hr:\n  ops: {}\n"
            )
            .is_empty()
        );
        assert!(check("sources:\n").is_empty());
    }

    #[test]
    fn empty_sources_are_refused() {
        assert_eq!(
            check("sources: {}\n"),
            ["f.yaml:1:10: sources: must list at least one source"]
        );
    }

    #[test]
    fn sources_entries_refuse_root_only_settings() {
        assert_eq!(
            check(
                "sources:\n  hr:\n    transport: http\n    privacy:\n      model: /m\n    database:\n      hots: a\n"
            ),
            [
                "f.yaml:3:5: sources.hr.transport: unknown field; expected one of database, privacy, ssh",
                "f.yaml:5:14: sources.hr.privacy.model: allowed at the root only",
                "f.yaml:7:7: sources.hr.database.hots: unknown field; expected one of backend, host, port, user, password, \
                 name, charset, ssl, ssl_ca, ssl_cert, ssl_key, ssl_verify_cert, readonly, max_pool_size, \
                 connection_timeout, query_timeout, max_query_timeout, page_size, max_cell_chars, max_response_chars",
            ]
        );
        assert_eq!(
            check("sources:\n  hr:\n    privacy:\n      modle: full\n"),
            [
                "f.yaml:4:7: sources.hr.privacy.modle: unknown field; expected one of mode, operator, key, categories, rules"
            ]
        );
        assert_eq!(
            check("sources:\n  hr: []\n"),
            ["f.yaml:2:7: sources.hr: expected mapping, found sequence"]
        );
    }

    #[test]
    fn root_and_sections_must_be_mappings_or_null() {
        assert_eq!(check("- a\n"), ["f.yaml:1:1: <root>: expected mapping, found sequence"]);
        assert_eq!(
            check("privacy: []\nssh: 1.5\n"),
            [
                "f.yaml:1:10: privacy: expected mapping, found sequence",
                "f.yaml:2:6: ssh: expected mapping, found float",
            ]
        );
        assert!(check("").is_empty());
        assert!(check("transport:\ndatabase:\nssh: ~\n").is_empty());
    }

    #[test]
    fn tagged_root_and_sections_are_rejected() {
        assert_eq!(
            check("!x\na: 1\n"),
            ["f.yaml:2:1: <root>: YAML tag !x is not supported"]
        );
        assert_eq!(
            check("database: !reset\n  host: a\nhttp:\n  allowed_origins: !reset []\n"),
            ["f.yaml:2:3: database: YAML tag !reset is not supported"]
        );
    }

    #[test]
    fn setting_values_are_not_checked() {
        assert!(check("transport: 1\ndatabase:\n  port: -5\n  host: [a]\n").is_empty());
        assert!(check("privacy:\n  rules: [1]\n").is_empty());
        assert!(check("privacy:\n  rules: {Bad: 1}\n").is_empty());
    }

    #[test]
    fn full_schema_checks_rule_shapes() {
        let document = document();
        let mut compiler = Compiler::new();
        compiler.add_resource(URL, document).expect("absolute");
        let mut schemas = Schemas::new();
        let index = compiler.compile(URL, &mut schemas).expect("compiles");
        let valid = |rules: serde_json::Value| {
            schemas
                .validate(&serde_json::json!({ "privacy": { "rules": rules } }), index)
                .is_ok()
        };
        let rule = |columns: serde_json::Value| serde_json::json!({ "columns": columns, "entity": "URL" });
        assert!(valid(serde_json::json!({
            "emails": { "columns": ["def.shop.users.email"], "entity": "EMAIL_ADDRESS", "operator": "mask" },
        })));
        for columns in [
            serde_json::json!(["users.email"]),
            serde_json::json!(["shop.users.email"]),
            serde_json::json!(["a.b.*.d"]),
            serde_json::json!(["*.*.users.*_id"]),
            // The loader alone checks key shape: classes may hold `.` and spaces.
            serde_json::json!(["t.first[ ]name"]),
            serde_json::json!(["shop.public.my[.]table.col"]),
            serde_json::json!(["t.{a,b}"]),
        ] {
            assert!(
                valid(serde_json::json!({ "emails": rule(columns.clone()) })),
                "{columns}"
            );
        }
        assert!(!valid(
            serde_json::json!({ "Bad": rule(serde_json::json!(["a.b.c.d"])) })
        ));
        assert!(!valid(serde_json::json!({ "emails": { "columns": ["a.b.c.d"] } })));
        for columns in [serde_json::json!([""]), serde_json::json!([])] {
            assert!(
                !valid(serde_json::json!({ "emails": rule(columns.clone()) })),
                "{columns}"
            );
        }
        assert!(!valid(serde_json::json!({
            "emails": { "columns": ["a.b.c.d"], "entity": "URL", "allow": ["join"] },
        })));
        assert!(!valid(serde_json::json!({
            "emails": { "columns": ["a.b.c.d"], "entity": "URL", "operator": "scramble" },
        })));
        assert!(valid(serde_json::json!({})));
    }

    const EE: &str = "https://example.com/ee.schema.json";

    #[test]
    fn exported_schema_is_the_embedded_one_under_the_callers_id_and_title() {
        let mut expected = document();
        expected["$id"] = Value::from(EE);
        expected["title"] = Value::from("ee config file");
        let exported = schema(EE, "ee config file", &[]);
        assert_eq!(exported, expected);
        let keys: Vec<&String> = exported.as_object().expect("object").keys().collect();
        let order: Vec<&String> = expected.as_object().expect("object").keys().collect();
        assert_eq!(keys, order, "keys keep their place");
    }

    /// A fragment owning the root section `name`, a closed object with a string `issuer`.
    fn section(name: &str) -> Value {
        serde_json::json!({ "properties": { name: {
            "type": ["object", "null"],
            "additionalProperties": false,
            "properties": { "issuer": { "type": ["string", "null"] } },
        } } })
    }

    #[test]
    fn exported_schema_checks_fragment_sections_after_the_dbmcp_ones() {
        let exported = schema(EE, "ee", &[section("auth"), section("rbac")]);
        let names: Vec<&String> = exported["properties"].as_object().expect("properties").keys().collect();
        let dbmcp = document()["properties"].as_object().expect("properties").len();
        assert_eq!(names[dbmcp..], ["auth", "rbac"], "appended in fragment order");
        let mut compiler = Compiler::new();
        compiler.add_resource(EE, exported).expect("absolute");
        let mut schemas = Schemas::new();
        let index = compiler.compile(EE, &mut schemas).expect("compiles");
        let valid = |file: Value| schemas.validate(&file, index).is_ok();
        assert!(valid(
            serde_json::json!({ "auth": { "issuer": "a" }, "transport": "http" })
        ));
        assert!(
            !valid(serde_json::json!({ "auth": { "issuer": 1 } })),
            "value keywords kept"
        );
        assert!(
            !valid(serde_json::json!({ "auth": { "isuser": "a" } })),
            "sections stay closed"
        );
        assert!(!valid(serde_json::json!({ "audit": {} })), "the root stays closed");
        assert!(
            !valid(serde_json::json!({ "transport": "smoke" })),
            "dbmcp values checked"
        );
    }

    #[test]
    #[should_panic(expected = "schema id must be an absolute URI")]
    fn a_relative_id_panics() {
        let _ = schema("ee.schema.json", "ee", &[]);
    }

    #[test]
    #[should_panic(expected = "schema id must not have a fragment")]
    fn an_id_with_a_fragment_panics() {
        let _ = schema("https://example.com/ee.schema.json#root", "ee", &[]);
    }

    #[test]
    #[should_panic(expected = "schema id must be an http or https URI")]
    fn an_id_with_another_scheme_panics() {
        let _ = schema("localhost:8080/ee.schema.json", "ee", &[]);
    }

    #[test]
    #[should_panic(expected = "schema id must not have whitespace or control characters")]
    fn an_id_with_surrounding_whitespace_panics() {
        let _ = schema(" https://example.com/ee.schema.json\n", "ee", &[]);
    }

    #[test]
    #[should_panic(expected = "schema id must not have whitespace or control characters")]
    fn an_id_with_an_inner_tab_panics() {
        let _ = schema("https://example.com/ee\t.schema.json", "ee", &[]);
    }

    #[test]
    #[should_panic(expected = "section http shadows a dbmcp section")]
    fn an_exported_section_shadowing_a_dbmcp_section_panics() {
        let _ = schema(EE, "ee", &[section("http")]);
    }
}
