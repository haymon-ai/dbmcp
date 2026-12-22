//! Untyped YAML tree with source locations, parsed by `serde-saphyr`.
//!
//! The loader parses the config file into a [`Node`] tree first: `${}`
//! interpolation and the `DBMCP_*` overlay run on this tree before anything
//! is cast to its type.

use std::fmt;

use indexmap::IndexMap;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_saphyr::{Location, Spanned, Tagged};

/// A YAML value whose children carry their source location.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    /// `~`, `null`, or an empty value.
    Null,
    /// A YAML 1.2 boolean (`true` / `false`).
    Bool(bool),
    /// A signed integer.
    Int(i64),
    /// An unsigned integer too large for [`Node::Int`].
    UInt(u64),
    /// A floating-point number.
    Float(f64),
    /// A string scalar.
    Str(String),
    /// A sequence.
    Seq(Vec<Spanned<Node>>),
    /// A mapping with string keys, in file order, each with its key's location.
    Map(IndexMap<String, (Location, Spanned<Node>)>),
    /// A node with a YAML tag outside the core schema; holds only the tag.
    Unsupported(String),
}

impl Node {
    /// Names the YAML type for value-free error messages.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "boolean",
            Self::Int(_) | Self::UInt(_) => "integer",
            Self::Float(_) => "float",
            Self::Str(_) => "string",
            Self::Seq(_) => "sequence",
            Self::Map(_) => "mapping",
            Self::Unsupported(_) => "tagged value",
        }
    }
}

/// A [`Node`] that remembers where it was written.
pub(crate) type SpannedNode = Spanned<Node>;

/// Parses YAML `text` into a tree; an empty document yields [`Node::Null`].
///
/// YAML 1.1 booleans (`yes`, `no`, `on`, `off`) stay strings, so an
/// unquoted `strict_host_key_checking: no` keeps its enum meaning. Core
/// schema tags (`!!str`, `!!int`, …) are kept; a node with any other tag,
/// YAML 1.1 types such as `!!binary` included, becomes [`Node::Unsupported`],
/// wherever it sits. A tagged mapping key makes its entry unsupported.
///
/// # Errors
///
/// Returns the `serde-saphyr` error, rendered without a source snippet.
pub(crate) fn parse(text: &str) -> Result<SpannedNode, serde_saphyr::Error> {
    if text.trim().is_empty() {
        return Ok(Spanned::new(Node::Null, Location::UNKNOWN, Location::UNKNOWN));
    }
    let options = serde_saphyr::options! {
        strict_booleans: true,
        with_snippet: false,
    };
    serde_saphyr::from_str_with_options(text, options).map(untag)
}

/// The YAML 1.2 core schema tags, as `!!str`, `!!int`, … resolve.
const CORE_TAGS: [&str; 7] = [
    "tag:yaml.org,2002:str",
    "tag:yaml.org,2002:int",
    "tag:yaml.org,2002:float",
    "tag:yaml.org,2002:bool",
    "tag:yaml.org,2002:null",
    "tag:yaml.org,2002:seq",
    "tag:yaml.org,2002:map",
];

/// Converts a tree to JSON, for a caller's root sections.
///
/// A node with an unsupported tag becomes `null`; the schema check refuses
/// it inside a caller's sections first.
pub(crate) fn to_value(node: &Node) -> serde_json::Value {
    use serde_json::Value;
    match node {
        Node::Null | Node::Unsupported(_) => Value::Null,
        Node::Bool(value) => Value::Bool(*value),
        Node::Int(value) => Value::from(*value),
        Node::UInt(value) => Value::from(*value),
        Node::Float(value) => Value::from(*value),
        Node::Str(value) => Value::String(value.clone()),
        Node::Seq(items) => Value::Array(items.iter().map(|item| to_value(&item.value)).collect()),
        Node::Map(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, (_, value))| (key.clone(), to_value(&value.value)))
                .collect(),
        ),
    }
}

/// Reports whether `tag` is a YAML type tag such as `!!binary`, never a user's text.
pub(crate) fn is_type_tag(tag: &str) -> bool {
    tag.strip_prefix("tag:yaml.org,2002:")
        .is_some_and(|name| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Returns `tag` when it lies outside the core schema.
fn unsupported(tag: Option<String>) -> Option<String> {
    tag.filter(|tag| !CORE_TAGS.contains(&tag.as_str()))
}

/// Replaces a node tagged outside the core schema with [`Node::Unsupported`].
fn untag(node: Spanned<Tagged<Node>>) -> SpannedNode {
    let Spanned {
        value: Tagged(value, tag),
        referenced,
        defined,
    } = node;
    let value = unsupported(tag).map_or(value, Node::Unsupported);
    Spanned::new(value, referenced, defined)
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a YAML value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Node, D::Error> {
        Node::deserialize(deserializer)
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Node, E> {
        Ok(Node::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Node, E> {
        Ok(Node::Int(v))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Node, E> {
        Ok(i64::try_from(v).map_or(Node::UInt(v), Node::Int))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Node, E> {
        Ok(Node::Float(v))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Node, E> {
        Ok(Node::Str(v.to_owned()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Node, E> {
        Ok(Node::Str(v))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<Spanned<Tagged<Node>>>()? {
            items.push(untag(item));
        }
        Ok(Node::Seq(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut entries = IndexMap::new();
        while let Some(key) = map.next_key::<Spanned<Tagged<String>>>()? {
            let value = untag(map.next_value::<Spanned<Tagged<Node>>>()?);
            let Tagged(name, tag) = key.value;
            // A tagged key makes its entry unsupported, reported at the key.
            let value = match unsupported(tag) {
                Some(tag) => Spanned::new(Node::Unsupported(tag), key.referenced, key.defined),
                None => value,
            };
            entries.insert(name, (key.referenced, value));
        }
        Ok(Node::Map(entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(node: &SpannedNode) -> IndexMap<&str, &SpannedNode> {
        match &node.value {
            Node::Map(map) => map.iter().map(|(key, (_, value))| (key.as_str(), value)).collect(),
            other => panic!("expected mapping, got {other:?}"),
        }
    }

    #[test]
    fn parses_nested_mapping_with_locations() {
        let root = parse("database:\n  port: 5432\n  host: db\n").expect("valid yaml");
        let database = map(&root)["database"];
        let port = map(database)["port"];
        assert_eq!(port.value, Node::Int(5432));
        assert_eq!(port.referenced.line(), 2);
        assert_eq!(port.referenced.column(), 9);
        assert_eq!(map(database)["host"].value, Node::Str("db".into()));
    }

    #[test]
    fn mapping_keys_keep_their_location() {
        let root = parse("database:\n  port: 5432\n").expect("valid yaml");
        let Node::Map(top) = &root.value else {
            panic!("expected mapping");
        };
        let Node::Map(database) = &top["database"].1.value else {
            panic!("expected mapping");
        };
        let (key, _) = &database["port"];
        assert_eq!((key.line(), key.column()), (2, 3));
    }

    #[test]
    fn yaml_1_1_booleans_stay_strings() {
        let root = parse("a: no\nb: yes\nc: on\nd: true\n").expect("valid yaml");
        let root = map(&root);
        assert_eq!(root["a"].value, Node::Str("no".into()));
        assert_eq!(root["b"].value, Node::Str("yes".into()));
        assert_eq!(root["c"].value, Node::Str("on".into()));
        assert_eq!(root["d"].value, Node::Bool(true));
    }

    #[test]
    fn quoted_number_stays_string() {
        let root = parse("port: \"5432\"\n").expect("valid yaml");
        assert_eq!(map(&root)["port"].value, Node::Str("5432".into()));
    }

    #[test]
    fn null_forms_parse_as_null() {
        let root = parse("a:\nb: null\nc: ~\nssh:\n").expect("valid yaml");
        for key in ["a", "b", "c", "ssh"] {
            assert_eq!(map(&root)[key].value, Node::Null, "{key}");
        }
    }

    #[test]
    fn sequences_keep_item_locations() {
        let root = parse("list:\n  - a\n  - b\n").expect("valid yaml");
        let Node::Seq(items) = &map(&root)["list"].value else {
            panic!("expected sequence");
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].referenced.line(), 3);
    }

    #[test]
    fn empty_document_is_null() {
        assert_eq!(parse("").expect("empty is valid").value, Node::Null);
        assert_eq!(parse("  \n# only a comment\n").map(|n| n.value).ok(), Some(Node::Null));
    }

    #[test]
    fn non_core_tags_become_unsupported_and_core_tags_are_kept() {
        let root = parse("a: !reset []\nb: !!str 5\nc: !!int 7\nd: !x\n  k: v\ne: [1, !y 2]\n").expect("valid yaml");
        let root = map(&root);
        assert_eq!(root["a"].value, Node::Unsupported("!reset".into()));
        assert_eq!((root["a"].referenced.line(), root["a"].referenced.column()), (1, 11));
        assert_eq!(root["b"].value, Node::Str("5".into()));
        assert_eq!(root["c"].value, Node::Int(7));
        assert_eq!(root["d"].value, Node::Unsupported("!x".into()));
        let Node::Seq(items) = &root["e"].value else {
            panic!("expected sequence");
        };
        assert_eq!(items[1].value, Node::Unsupported("!y".into()));
    }

    #[test]
    fn yaml_1_1_type_tags_are_unsupported() {
        let root = parse("a: !!binary c2VjcmV0\nb: !!set {x, y}\n").expect("valid yaml");
        let root = map(&root);
        assert_eq!(root["a"].value, Node::Unsupported("tag:yaml.org,2002:binary".into()));
        assert_eq!(root["b"].value, Node::Unsupported("tag:yaml.org,2002:set".into()));
        // serde-saphyr rejects a timestamp before the tag reaches the tree.
        assert!(parse("c: !!timestamp 2001-12-14\n").is_err());
    }

    #[test]
    fn tagged_keys_make_their_entry_unsupported_at_the_key() {
        let root = parse("!x database:\n  !y host: a\n  !!str port: 1\n").expect("valid yaml");
        let root = map(&root);
        let database = root["database"];
        assert_eq!(database.value, Node::Unsupported("!x".into()));
        assert_eq!((database.referenced.line(), database.referenced.column()), (1, 4));
        let root = parse("database:\n  !y host: a\n  !!str port: 1\n").expect("valid yaml");
        let database = map(&root)["database"];
        assert_eq!(map(database)["host"].value, Node::Unsupported("!y".into()));
        assert_eq!(map(database)["port"].value, Node::Int(1));
    }

    #[test]
    fn tagged_root_is_unsupported() {
        assert_eq!(
            parse("!override\na: 1\n").expect("valid yaml").value,
            Node::Unsupported("!override".into())
        );
    }

    #[test]
    fn syntax_error_has_location() {
        let error = parse("a: [1, 2\n").expect_err("unterminated flow sequence");
        assert!(error.location().is_some());
    }
}
