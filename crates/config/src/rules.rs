//! Casts one config file's `privacy.rules` map and resolves the winning rules.
//!
//! `privacy.rules` is a map of named rules; each lists column keys of two to
//! four segments (`[[catalog.]schema.]table.column`) with an entity and an
//! optional operator. [`cast`] checks a file's value whole: names, fields,
//! key shape, the entity, and the operator. [`resolve`] turns the winning
//! rules into [`privacy::ColumnRule`]s once the backend is known: it fills each short
//! key's leading segments, checks written catalogs, and finds repeats.
//! Reasons are value-free: they name the rule and the item index, never a
//! column key.

use std::collections::HashMap;

use indexmap::IndexMap;
use serde_saphyr::{Location, Spanned};

use crate::choices;
use crate::error::{ConfigError, Diagnostic, into_result};
use crate::node::{self, Node};
use crate::registry;
use dbmcp_miniglob::{Segment, fold, parse};
use dbmcp_types::privacy::Entity;
use dbmcp_types::{privacy, source};

/// One named rule as a config file wrote it, with folded keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rule {
    /// The rule's name.
    pub name: String,
    /// Each listed column's keys, one per brace alternative, in bash order.
    pub columns: Vec<Vec<Key>>,
    /// The entity the columns hold.
    pub entity: Entity,
    /// The rule's operator; `None` inherits `privacy.operator`.
    pub operator: Option<privacy::Operator>,
}

/// One alternative of a column key as written, its segments folded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Key {
    /// `table.column`.
    Table([Segment; 2]),
    /// `schema.table.column`.
    Schema([Segment; 3]),
    /// `catalog.schema.table.column`.
    Full([Segment; 4]),
}

/// The fields a rule may set.
const FIELDS: &str = "columns, entity, operator";

/// Casts a `privacy.rules` mapping into its rules, in file order.
///
/// # Errors
///
/// Returns the first value-free reason, prefixed with the rule's name, or
/// with `rule <index>` when the name itself is invalid (a misplaced column
/// key must not be echoed): a bad name, a rule that is not a mapping, an unknown or missing field, an
/// empty or malformed column list, or an unknown entity or operator.
pub(crate) fn cast(entries: &IndexMap<String, (Location, Spanned<Node>)>) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::with_capacity(entries.len());
    for (index, (name, (_, node))) in entries.iter().enumerate() {
        if !valid_name(name) {
            return Err(format!("rule {index}: rule name must use only a-z, 0-9, _ and -"));
        }
        rules.push(rule(name, &node.value).map_err(|reason| format!("{name}: {reason}"))?);
    }
    Ok(rules)
}

/// Resolves rules into one [`privacy::ColumnRule`] per kept brace alternative, keys filled.
///
/// Alternatives of one item share its rule name and item index.
///
/// Segments drop from the left, as in the engine's own qualified names:
/// `MySQL`/`MariaDB` fill catalog `def` and schema `source.database`;
/// `PostgreSQL` fills catalog `source.database` and schema `public`; `SQLite`
/// fills `main.main`. A rule's own operator wins over `operator`.
///
/// # Errors
///
/// Returns every value-free problem: per rule, the items whose missing
/// segment needs an unset `source.database`, and the full keys whose catalog
/// does not fit the backend; then each column listed again.
pub(crate) fn resolve(
    rules: &[Rule],
    source: &source::Config,
    operator: privacy::Operator,
) -> Result<Vec<privacy::ColumnRule>, Vec<Diagnostic>> {
    let backend = source.backend;
    let pinned = source.database.as_deref().map(fold);
    let (catalog, schema) = match backend {
        source::Backend::Mysql | source::Backend::Mariadb => (Some("def".to_owned()), pinned),
        source::Backend::Sqlite => (Some("main".to_owned()), Some("main".to_owned())),
        source::Backend::Postgres => (pinned, Some("public".to_owned())),
    };
    let list = |items: &[usize]| {
        items
            .iter()
            .map(|item| format!("item {item}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut resolved = Vec::new();
    let mut errors = Vec::new();
    for rule in rules {
        let mut incomplete = Vec::new();
        let mut foreign = Vec::new();
        for (item, alternatives) in rule.columns.iter().enumerate() {
            for key in alternatives {
                let full = match key {
                    Key::Full(key) => {
                        // A wildcard catalog rules every database it matches.
                        if catalog.as_ref().is_some_and(|catalog| !key[0].matches(catalog))
                            && foreign.last() != Some(&item)
                        {
                            foreign.push(item);
                        }
                        Some(key.clone())
                    }
                    // Filled segments are names, never patterns: `source.database` may hold `*`.
                    Key::Schema([schema, table, column]) => catalog
                        .clone()
                        .map(|catalog| [Segment::exact(&catalog), schema.clone(), table.clone(), column.clone()]),
                    Key::Table([table, column]) => catalog.clone().zip(schema.clone()).map(|(catalog, schema)| {
                        [
                            Segment::exact(&catalog),
                            Segment::exact(&schema),
                            table.clone(),
                            column.clone(),
                        ]
                    }),
                };
                let Some(key) = full else {
                    if incomplete.last() != Some(&item) {
                        incomplete.push(item);
                    }
                    continue;
                };
                resolved.push(privacy::ColumnRule {
                    name: rule.name.clone(),
                    item,
                    key,
                    entity: rule.entity,
                    operator: rule.operator.unwrap_or(operator),
                });
            }
        }
        if !incomplete.is_empty() {
            errors.push(
                Diagnostic::new(ConfigError::PrivacyRuleNeedsDatabase {
                    rule: rule.name.clone(),
                    items: list(&incomplete),
                    backend,
                })
                .involving(&[registry::PRIVACY_RULES, registry::SOURCE_BACKEND])
                .missing(&[registry::SOURCE_DATABASE]),
            );
        }
        if !foreign.is_empty() {
            errors.push(
                Diagnostic::new(ConfigError::PrivacyRuleCatalog {
                    rule: rule.name.clone(),
                    items: list(&foreign),
                    // PostgreSQL's catalog comes from config; name the setting, not its value.
                    expected: match backend {
                        source::Backend::Postgres => registry::SOURCE_DATABASE.path.to_owned(),
                        _ => catalog.clone().unwrap_or_default(),
                    },
                    backend,
                })
                .involving(match backend {
                    source::Backend::Postgres => &[
                        registry::PRIVACY_RULES,
                        registry::SOURCE_BACKEND,
                        registry::SOURCE_DATABASE,
                    ],
                    _ => &[registry::PRIVACY_RULES, registry::SOURCE_BACKEND],
                }),
            );
        }
    }
    let (kept, repeated) = repeats(resolved, catalog.as_deref());
    errors.extend(repeated);
    into_result(errors).map(|()| kept)
}

/// Drops alternatives their own item repeats; reports items listed again.
///
/// Across items, an equal key names the first earlier item holding it, once
/// per such item; the whole item only when every kept alternative is meant.
/// A wildcard catalog that matches a non-empty `catalog` counts as `catalog`;
/// the backend never fills an empty one.
fn repeats(columns: Vec<privacy::ColumnRule>, catalog: Option<&str>) -> (Vec<privacy::ColumnRule>, Vec<Diagnostic>) {
    let catalog = catalog.filter(|catalog| !catalog.is_empty());
    let keys: Vec<[Segment; 4]> = columns
        .iter()
        .map(|column| {
            let mut key = column.key.clone();
            if let Some(catalog) = catalog
                && key[0].matches(catalog)
            {
                key[0] = Segment::exact(catalog);
            }
            key
        })
        .collect();
    // Kept alternatives, as indices into `columns`, one list per item.
    let mut items: Vec<Vec<usize>> = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        let same_item = index > 0 && columns[index - 1].name == column.name && columns[index - 1].item == column.item;
        if !same_item {
            items.push(Vec::new());
        }
        let own = items.last_mut().expect("an item per column");
        // As written: dropping a wildcard alternative would allow writes.
        if !own.iter().any(|&at| columns[at].key == column.key) {
            own.push(index);
        }
    }
    // The first item holding each key.
    let mut holding: HashMap<&[Segment; 4], usize> = HashMap::new();
    let mut errors = Vec::new();
    for (at, item) in items.iter().enumerate() {
        let column = &columns[item[0]];
        // Each repeated alternative names the first earlier item holding its key.
        let holders: Vec<Option<usize>> = item.iter().map(|&own| holding.get(&keys[own]).copied()).collect();
        let mut firsts: Vec<usize> = holders.iter().flatten().copied().collect();
        firsts.sort_unstable();
        firsts.dedup();
        for &first in &firsts {
            let whole = holders.iter().all(|holder| *holder == Some(first));
            let first = &columns[items[first][0]];
            let error = if first.name == column.name {
                ConfigError::PrivacyRuleRepeat {
                    rule: column.name.clone(),
                    item: column.item,
                    whole,
                    first: first.item,
                }
            } else {
                ConfigError::PrivacyRuleShared {
                    rule: column.name.clone(),
                    item: column.item,
                    whole,
                    other: first.name.clone(),
                }
            };
            errors.push(Diagnostic::new(error).involving(&[registry::PRIVACY_RULES]));
        }
        for &own in item {
            holding.entry(&keys[own]).or_insert(at);
        }
    }
    let mut kept = vec![false; columns.len()];
    for &index in items.iter().flatten() {
        kept[index] = true;
    }
    let kept = columns
        .into_iter()
        .zip(kept)
        .filter_map(|(column, kept)| kept.then_some(column))
        .collect();
    (kept, errors)
}

/// Returns whether a rule name is non-empty `a-z`, `0-9`, `_`, and `-`.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Casts one rule's body; reasons are not yet prefixed with its name.
fn rule(name: &str, node: &Node) -> Result<Rule, String> {
    let fields = match node {
        Node::Map(fields) => fields,
        other => return Err(unexpected("mapping", other)),
    };
    if let Some(field) = fields
        .keys()
        .find(|f| !["columns", "entity", "operator"].contains(&f.as_str()))
    {
        return Err(format!("{field}: unknown field; expected one of {FIELDS}"));
    }
    // A field set to null counts as missing.
    let field = |key: &str| {
        fields
            .get(key)
            .map(|(_, node)| &node.value)
            .filter(|node| !matches!(node, Node::Null))
    };
    let columns = columns(field("columns").ok_or("columns: required")?).map_err(|r| format!("columns: {r}"))?;
    let entity = entity(field("entity").ok_or("entity: required")?).map_err(|r| format!("entity: {r}"))?;
    let operator = match field("operator") {
        None => None,
        Some(node) => operator(node).map_err(|r| format!("operator: {r}"))?,
    };
    Ok(Rule {
        name: name.to_owned(),
        columns,
        entity,
        operator,
    })
}

/// Casts a rule's `columns` list into each item's folded alternatives.
fn columns(node: &Node) -> Result<Vec<Vec<Key>>, String> {
    let items = match node {
        Node::Seq(items) => items,
        Node::Unsupported(tag) => return Err(registry::unsupported_tag(tag)),
        other => return Err(unexpected("sequence", other)),
    };
    if items.is_empty() {
        return Err("must not be empty".into());
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| key(&item.value).map_err(|reason| format!("item {i}: {reason}")))
        .collect()
}

/// Splits one column key into its alternatives, each of two to four folded segments.
fn key(node: &Node) -> Result<Vec<Key>, String> {
    let text = match node {
        Node::Str(text) => text,
        // An unquoted `!`, `[`, `{` or `?` key is YAML syntax; a local tag may be the key itself.
        Node::Unsupported(tag) if node::is_type_tag(tag) => return Err(registry::unsupported_tag(tag)),
        Node::Unsupported(_) => return Err("YAML tag; quote keys that start with !".into()),
        Node::Seq(_) | Node::Map(_) => {
            return Err(format!(
                "{}; quote keys that start with [, {{, ! or ?",
                unexpected("string", node)
            ));
        }
        other => return Err(unexpected("string", other)),
    };
    let alternatives = parse(text, '.').map_err(|error| error.to_string())?;
    alternatives
        .into_iter()
        .map(|segments| match segments.len() {
            2 => Ok(Key::Table(segments.try_into().expect("two segments"))),
            3 => Ok(Key::Schema(segments.try_into().expect("three segments"))),
            4 => Ok(Key::Full(segments.try_into().expect("four segments"))),
            count => Err(format!(
                "expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found {count}"
            )),
        })
        .collect()
}

fn entity(node: &Node) -> Result<Entity, String> {
    match node {
        Node::Str(text) => text
            .parse()
            .map_err(|_| "unknown entity type; see the data types page".into()),
        Node::Unsupported(tag) => Err(registry::unsupported_tag(tag)),
        other => Err(unexpected("string", other)),
    }
}

/// Casts a rule's operator like `privacy.operator`; `null` inherits it.
fn operator(node: &Node) -> Result<Option<privacy::Operator>, String> {
    match node {
        Node::Null => Ok(None),
        Node::Str(text) => choices::PRIVACY_OPERATOR
            .iter()
            .find(|(name, _)| name == text)
            .map(|&(_, operator)| Some(operator))
            .ok_or_else(|| format!("expected one of {}", registry::PRIVACY_OPERATOR_NAMES.join(", "))),
        other => Err(unexpected("string", other)),
    }
}

/// Renders the reason for a node of the wrong type.
fn unexpected(expected: &str, found: &Node) -> String {
    match found {
        Node::Unsupported(tag) => registry::unsupported_tag(tag),
        other => format!("expected {expected}, found {}", other.kind()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::source::tests::source_config;

    /// Parses one-alternative full keys as the resolver's expected output.
    fn keys(texts: &[&str]) -> Vec<Vec<Segment>> {
        texts
            .iter()
            .map(|text| parse(text, '.').expect("valid key").remove(0))
            .collect()
    }

    /// Casts a `columns` list of `items`; the reason for the first bad one.
    fn columns_error(items: Vec<Node>) -> String {
        let items = items
            .into_iter()
            .map(|node| Spanned::new(node, Location::UNKNOWN, Location::UNKNOWN))
            .collect();
        columns(&Node::Seq(items)).expect_err("a bad item")
    }

    /// Resolves `rules` of `(name, keys)` on `backend`; returns full keys or error messages.
    fn resolved(
        backend: source::Backend,
        name: Option<&str>,
        rules: &[(&str, &[&str])],
    ) -> Result<Vec<Vec<Segment>>, Vec<String>> {
        let rules: Vec<Rule> = rules
            .iter()
            .map(|(rule, keys)| Rule {
                name: (*rule).to_owned(),
                columns: keys
                    .iter()
                    .map(|text| key(&Node::Str((*text).to_owned())).expect("valid key"))
                    .collect(),
                entity: Entity::Url,
                operator: None,
            })
            .collect();
        let config = source::Config {
            database: name.map(str::to_owned),
            ..source_config(backend)
        };
        resolve(&rules, &config, privacy::Operator::Hash)
            .map(|columns| columns.iter().map(|column| column.key.to_vec()).collect())
            .map_err(|errors| errors.iter().map(|error| error.error.to_string()).collect())
    }

    /// Resolves one `emails` rule over `keys`.
    fn emails(backend: source::Backend, name: Option<&str>, keys: &[&str]) -> Result<Vec<Vec<Segment>>, Vec<String>> {
        resolved(backend, name, &[("emails", keys)])
    }

    #[test]
    fn short_keys_fill_leading_segments_per_backend() {
        use source::Backend::{Mariadb, Mysql, Postgres, Sqlite};
        let cases = [
            (Mysql, None, "Shop.Users.Email", "def.shop.users.email"),
            (Mysql, Some("Shop"), "users.email", "def.shop.users.email"),
            (Mysql, Some("shop"), "other.users.email", "def.other.users.email"),
            (Mariadb, Some("shop"), "users.email", "def.shop.users.email"),
            (Postgres, Some("Shop"), "users.email", "shop.public.users.email"),
            (Postgres, Some("shop"), "audit.users.email", "shop.audit.users.email"),
            (Postgres, None, "shop.audit.users.email", "shop.audit.users.email"),
            (Sqlite, Some("app.db"), "users.email", "main.main.users.email"),
            (Sqlite, Some("app.db"), "aux.users.email", "main.aux.users.email"),
        ];
        for (backend, name, key, expanded) in cases {
            assert_eq!(emails(backend, name, &[key]), Ok(keys(&[expanded])), "{backend} {key}");
        }
    }

    #[test]
    fn short_keys_without_their_database_need_database_name() {
        for (backend, keys, items) in [
            (
                source::Backend::Mysql,
                &["users.email", "shop.users.email"][..],
                "item 0",
            ),
            (source::Backend::Mariadb, &["users.email"][..], "item 0"),
            (
                source::Backend::Postgres,
                &["users.email", "public.users.email", "shop.public.users.email"][..],
                "item 0, item 1",
            ),
        ] {
            assert_eq!(
                emails(backend, None, keys),
                Err(vec![format!(
                    "privacy.rules: emails: columns: {items}: a key without its database requires source.database on {backend}"
                )]),
                "{backend}"
            );
        }
    }

    #[test]
    fn full_key_catalogs_must_fit_the_backend() {
        use source::Backend::{Mariadb, Mysql, Postgres, Sqlite};
        assert!(emails(Mysql, None, &["DEF.s.t.c"]).is_ok());
        assert_eq!(
            emails(Mariadb, None, &["def.s.t.a", "main.s.t.b", "x.s.t.c"]),
            Err(vec![
                "privacy.rules: emails: columns: item 1, item 2: catalog segment must be def on mariadb".to_owned()
            ])
        );
        assert!(emails(Sqlite, Some("app.db"), &["Main.s.t.c"]).is_ok());
        assert_eq!(
            emails(Sqlite, Some("app.db"), &["def.s.t.c"]),
            Err(vec![
                "privacy.rules: emails: columns: item 0: catalog segment must be main on sqlite".to_owned()
            ])
        );
        assert!(emails(Postgres, Some("Shop"), &["shop.public.t.c"]).is_ok());
        assert_eq!(
            emails(Postgres, Some("shop"), &["other.public.t.c"]),
            Err(vec![
                "privacy.rules: emails: columns: item 0: catalog segment must be source.database on postgres"
                    .to_owned()
            ])
        );
        assert!(emails(Postgres, None, &["anything.public.t.c"]).is_ok());
    }

    #[test]
    fn wildcard_segments_expand_and_match_any_segment() {
        // `*` fills like a name: short keys expand, a matching catalog passes the check.
        assert_eq!(
            emails(
                source::Backend::Postgres,
                Some("shop"),
                &["*.users.email", "*.*.orders.email"]
            ),
            Ok(keys(&["shop.*.users.email", "*.*.orders.email"]))
        );
        assert_eq!(
            emails(
                source::Backend::Mysql,
                None,
                &["*ef.shop.users.email", "def.tenant_*.users.email"]
            ),
            Ok(keys(&["*ef.shop.users.email", "def.tenant_*.users.email"]))
        );
    }

    #[test]
    fn a_mismatched_wildcard_catalog_is_still_foreign() {
        assert_eq!(
            emails(source::Backend::Mysql, None, &["ma*s.shop.users.email"]),
            Err(vec![
                "privacy.rules: emails: columns: item 0: catalog segment must be def on mysql".to_owned()
            ])
        );
        assert_eq!(
            emails(source::Backend::Postgres, Some("shop"), &["*hop.public.users.email"]),
            Ok(keys(&["*hop.public.users.email"]))
        );
    }

    #[test]
    fn a_pinned_database_name_with_a_star_fills_a_name_not_a_pattern() {
        use source::Backend::{Mysql, Postgres};
        let cases = [
            (Mysql, ["def", "tenant_*", "users", "email"]),
            (Postgres, ["tenant_*", "public", "users", "email"]),
        ];
        for (backend, expanded) in cases {
            let resolved = emails(backend, Some("Tenant_*"), &["users.email"]);
            assert_eq!(resolved, Ok(vec![expanded.map(Segment::exact).to_vec()]), "{backend}");
        }
    }

    #[test]
    fn wildcard_anywhere_in_a_segment_is_valid() {
        let node = |text: &str| Node::Str(text.to_owned());
        for key in [
            "*.users.email",
            "public.*.ssn",
            "shop.public.users.*_user_id",
            "tenant_*.users.email",
            "*.*.users.email*",
            "*.*.*.pii_*_ssn",
        ] {
            assert!(super::key(&node(key)).is_ok(), "{key}");
        }
    }

    #[test]
    fn each_key_fault_names_its_item_and_never_the_key() {
        let cases = [
            (
                "a.[bc",
                "unclosed character class; missing ], or write [[] for a literal [",
            ),
            ("a.[!b]", "negated character classes ([!…], [^…]) are not supported yet"),
            ("a.[^b]", "negated character classes ([!…], [^…]) are not supported yet"),
            (
                "a.[z-a]",
                "invalid range in a character class; a range joins two ASCII letters or two digits, low to high",
            ),
            (
                "a.[İ]",
                "character class member lowercases to several characters; write it outside the class",
            ),
            ("a.b]", "stray ]; write []] for a literal ]"),
            ("a.{b,c", "unclosed braces; missing }, or write [{] for a literal {"),
            ("a.b}", "stray }; write [}] for a literal }"),
            ("a.b,c", "stray , outside braces; write [,] for a literal ,"),
            ("a.{b,{c,d}}", "nested braces are not supported"),
            ("a.{b,}", "empty alternative in braces"),
            ("a.{b}", "braces need at least two alternatives"),
            (
                "a.{b.c,d}",
                ". inside braces; braces stay within one segment, or write [.] for a literal .",
            ),
            ("a.b**", "consecutive * in a segment"),
            ("a.*{*,b}", "consecutive * in a segment"),
            // The cap counts the raw product, repeats included.
            (
                "a.{b,b,b,b,b,b,b,b}{b,b,b,b,b,b,b,b}{b,b}",
                "braces expand to more than 64 alternatives",
            ),
            ("a..b", "empty segment"),
            ("a.* b", "whitespace in a segment; write [ ] for a literal space"),
            (
                "a.`b`",
                "quotes are not supported; write the name as the catalog stores it, with [\"] or [`] for a literal quote",
            ),
            (
                "a",
                "expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found 1",
            ),
            (
                "a.b.c.d.{e,f}",
                "expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found 5",
            ),
        ];
        for (key, text) in cases {
            let items = vec![Node::Str("t.c".into()), Node::Str(key.into())];
            assert_eq!(columns_error(items), format!("item 1: {text}"), "{key}");
        }
    }

    #[test]
    fn a_class_holding_a_dot_counts_as_one_segment() {
        assert!(super::key(&Node::Str("a[.]b.c".into())).is_ok());
        assert_eq!(
            columns_error(vec![Node::Str("a[.]b".into())]),
            "item 0: expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found 1"
        );
    }

    #[test]
    fn unquoted_pattern_keys_get_a_yaml_hint() {
        let hint = "; quote keys that start with [, {, ! or ?";
        assert_eq!(
            columns_error(vec![Node::Seq(Vec::new())]),
            format!("item 0: expected string, found sequence{hint}")
        );
        assert_eq!(
            columns_error(vec![Node::Map(IndexMap::new())]),
            format!("item 0: expected string, found mapping{hint}")
        );
        assert_eq!(
            columns_error(vec![Node::Unsupported("!secret".into())]),
            "item 0: YAML tag; quote keys that start with !"
        );
        // A YAML type tag is no key, so it is named.
        assert_eq!(
            columns_error(vec![Node::Unsupported("tag:yaml.org,2002:binary".into())]),
            "item 0: YAML tag tag:yaml.org,2002:binary is not supported"
        );
        assert_eq!(
            columns_error(vec![Node::Unsupported("tag:yaml.org,2002:t.c".into())]),
            "item 0: YAML tag; quote keys that start with !"
        );
        assert_eq!(
            columns_error(vec![Node::Int(1)]),
            "item 0: expected string, found integer"
        );
        // Outside the items, the generic texts stay.
        assert_eq!(
            columns(&Node::Unsupported("!x".into())).expect_err("tagged list"),
            "YAML tag !x is not supported"
        );
    }

    #[test]
    fn brace_alternatives_take_their_keys_place_in_bash_order() {
        assert_eq!(
            emails(source::Backend::Postgres, Some("shop"), &["a.b", "{u,v}.{x,y}", "c.d"]),
            Ok(keys(&[
                "shop.public.a.b",
                "shop.public.u.x",
                "shop.public.u.y",
                "shop.public.v.x",
                "shop.public.v.y",
                "shop.public.c.d",
            ]))
        );
    }

    #[test]
    fn an_alternative_its_own_item_repeats_is_dropped_silently() {
        // A wildcard catalog stays beside the filled one, in either order.
        for key in ["{def,*}.s.t.c", "{*,def}.s.t.c"] {
            let resolved = emails(source::Backend::Mysql, None, &[key]).expect("valid rule");
            assert_eq!(resolved.len(), 2, "{key}");
        }
        let backend = source::Backend::Postgres;
        assert_eq!(
            emails(backend, Some("shop"), &["t.{a,A}"]),
            Ok(keys(&["shop.public.t.a"]))
        );
        // Alternatives that only overlap all stay.
        assert_eq!(
            emails(backend, Some("shop"), &["t.{*,a}"]),
            Ok(keys(&["shop.public.t.*", "shop.public.t.a"]))
        );
    }

    #[test]
    fn each_repeated_alternative_names_the_first_item_holding_its_key() {
        let backend = source::Backend::Postgres;
        assert_eq!(
            emails(backend, Some("shop"), &["t.a", "t.{b,a}", "t.{a,b}"]),
            Err(vec![
                "privacy.rules: emails: columns: an alternative of item 1 repeats item 0".to_owned(),
                "privacy.rules: emails: columns: an alternative of item 2 repeats item 0".to_owned(),
                "privacy.rules: emails: columns: an alternative of item 2 repeats item 1".to_owned(),
            ])
        );
        assert_eq!(
            resolved(
                backend,
                Some("shop"),
                &[("a", &["t.{x,y}"]), ("b", &["t.{y,x}", "t.{z,x}"])]
            ),
            Err(vec![
                "privacy.rules: b: columns: item 0 is also in rule a".to_owned(),
                "privacy.rules: b: columns: an alternative of item 1 is also in rule a".to_owned(),
            ])
        );
        // A key held by several earlier items names only the first.
        assert_eq!(
            resolved(
                backend,
                Some("shop"),
                &[("a", &["t.x"]), ("b", &["t.{x,y}"]), ("c", &["t.{y,x}"])]
            ),
            Err(vec![
                "privacy.rules: b: columns: an alternative of item 0 is also in rule a".to_owned(),
                "privacy.rules: c: columns: an alternative of item 0 is also in rule a".to_owned(),
                "privacy.rules: c: columns: an alternative of item 0 is also in rule b".to_owned(),
            ])
        );
    }

    #[test]
    fn each_alternative_catalog_must_fit_the_backend() {
        assert_eq!(
            emails(source::Backend::Mysql, None, &["{def,main}.s.t.c", "def.s.t.{a,b}"]),
            Err(vec![
                "privacy.rules: emails: columns: item 0: catalog segment must be def on mysql".to_owned()
            ])
        );
    }

    #[test]
    fn question_marks_and_classes_refuse_writes_and_braces_alone_do_not() {
        let rules = [Rule {
            name: "r".into(),
            columns: ["t.a?", "t.[bc]", "t.[.]", "t.{d,e}", "t.{f*,g}"]
                .iter()
                .map(|text| key(&Node::Str((*text).to_owned())).expect("valid key"))
                .collect(),
            entity: Entity::Url,
            operator: None,
        }];
        let config = source::Config {
            database: Some("shop".into()),
            ..source_config(source::Backend::Postgres)
        };
        let wildcard: Vec<bool> = resolve(&rules, &config, privacy::Operator::Hash)
            .expect("valid rules")
            .iter()
            .map(privacy::ColumnRule::is_wildcard)
            .collect();
        assert_eq!(wildcard, [true, true, false, false, false, true, false]);
    }

    #[test]
    fn keys_earlier_keys_cover_are_kept() {
        let backend = source::Backend::Postgres;
        assert_eq!(
            resolved(
                backend,
                Some("shop"),
                &[("hash-all", &["*.*.*.ssn"]), ("ssn-mask", &["users.ssn"])]
            ),
            Ok(keys(&["*.*.*.ssn", "shop.public.users.ssn"]))
        );
        assert_eq!(
            resolved(
                backend,
                Some("shop"),
                &[("x", &["t.x*"]), ("y", &["t.y*"]), ("b", &["t.{x?,y?}"])]
            ),
            Ok(keys(&[
                "shop.public.t.x*",
                "shop.public.t.y*",
                "shop.public.t.x?",
                "shop.public.t.y?"
            ]))
        );
    }

    #[test]
    fn a_key_that_matches_no_column_is_kept() {
        // An empty source.database fills an empty catalog; the rule stays.
        assert_eq!(
            resolved(
                source::Backend::Postgres,
                Some(""),
                &[("all", &["*.*.*.*"]), ("emails", &["users.email"])]
            ),
            Ok(vec![
                parse("*.*.*.*", '.').expect("valid key").remove(0),
                vec![
                    Segment::exact(""),
                    Segment::exact("public"),
                    Segment::exact("users"),
                    Segment::exact("email"),
                ]
            ])
        );
        // Nor does a wildcard catalog read as the empty one.
        assert_eq!(
            resolved(
                source::Backend::Postgres,
                Some(""),
                &[("a", &["public.users.ssn"]), ("b", &["*.public.users.ssn"])]
            ),
            Ok(vec![
                vec![
                    Segment::exact(""),
                    Segment::exact("public"),
                    Segment::exact("users"),
                    Segment::exact("ssn"),
                ],
                parse("*.public.users.ssn", '.').expect("valid key").remove(0),
            ])
        );
    }

    #[test]
    fn a_wildcard_catalog_reads_as_the_catalog_the_backend_fills() {
        assert_eq!(
            resolved(
                source::Backend::Mysql,
                None,
                &[("a", &["*.users.ssn"]), ("b", &["*.*.users.ssn"])]
            ),
            Err(vec!["privacy.rules: b: columns: item 0 is also in rule a".to_owned()])
        );
    }

    #[test]
    fn a_column_listed_twice_is_found_after_expansion() {
        assert_eq!(
            emails(
                source::Backend::Mysql,
                Some("shop"),
                &["users.email", "def.shop.users.email", "SHOP.Users.Email"]
            ),
            Err(vec![
                "privacy.rules: emails: columns: item 1 repeats item 0".to_owned(),
                "privacy.rules: emails: columns: item 2 repeats item 0".to_owned(),
            ])
        );
        assert_eq!(
            resolved(
                source::Backend::Sqlite,
                Some("app.db"),
                &[("emails", &["users.email"]), ("cards", &["main.main.users.email"])]
            ),
            Err(vec![
                "privacy.rules: cards: columns: item 0 is also in rule emails".to_owned()
            ])
        );
    }
}
