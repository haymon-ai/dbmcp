//! Column rules in file order, indexed for lookup by folded name.

use std::collections::{HashMap, HashSet};

use super::ColumnRule;

/// Column rules in file order, with exact keys indexed.
///
/// Rules match in file order and the first match wins. A lookup takes the
/// first rule holding the exact key from a map and checks only the pattern
/// rules listed before it, so exact keys cost one hash lookup however many
/// rules there are.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    /// Every rule, in file order.
    list: Vec<ColumnRule>,
    /// The first rule per all-exact key.
    exact: HashMap<[String; 4], usize>,
    /// Rules holding a pattern segment, in file order.
    patterns: Vec<usize>,
    /// Relations (`catalog.schema.table`) some rule names with exact segments.
    relations: HashSet<[String; 3]>,
    /// Rules with a pattern in the catalog, schema, or table segment, in file order.
    relation_patterns: Vec<usize>,
}

impl Rules {
    /// Indexes `list`, kept in its order.
    #[must_use]
    pub fn new(list: Vec<ColumnRule>) -> Self {
        let mut exact = HashMap::new();
        let mut patterns = Vec::new();
        let mut relations = HashSet::new();
        let mut relation_patterns = Vec::new();
        for (index, rule) in list.iter().enumerate() {
            let [catalog, schema, table, column] = rule.key.each_ref().map(|segment| segment.as_exact());
            let (Some(catalog), Some(schema), Some(table)) = (catalog, schema, table) else {
                relation_patterns.push(index);
                patterns.push(index);
                continue;
            };
            relations.insert([catalog, schema, table].map(str::to_owned));
            if let Some(column) = column {
                exact
                    .entry([catalog, schema, table, column].map(str::to_owned))
                    .or_insert(index);
            } else {
                patterns.push(index);
            }
        }
        Self {
            list,
            exact,
            patterns,
            relations,
            relation_patterns,
        }
    }

    /// Every rule, in file order.
    #[must_use]
    pub fn as_slice(&self) -> &[ColumnRule] {
        &self.list
    }

    /// Iterates every rule, in file order.
    pub fn iter(&self) -> std::slice::Iter<'_, ColumnRule> {
        self.list.iter()
    }

    /// Reports whether there are no rules.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Returns the first rule whose key matches a folded `catalog.schema.table.column`.
    #[must_use]
    pub fn first(&self, key: &[String; 4]) -> Option<&ColumnRule> {
        let exact = self.exact.get(key).copied();
        self.patterns
            .iter()
            .copied()
            .take_while(|&index| exact.is_none_or(|exact| index < exact))
            .find(|&index| {
                self.list[index]
                    .key
                    .iter()
                    .zip(key)
                    .all(|(segment, name)| segment.matches(name))
            })
            .or(exact)
            .map(|index| &self.list[index])
    }

    /// Reports whether any rule's catalog, schema, and table segments match a folded relation.
    #[must_use]
    pub fn names(&self, relation: &[String; 3]) -> bool {
        self.relations.contains(relation)
            || self.relation_patterns.iter().any(|&index| {
                self.list[index].key[..3]
                    .iter()
                    .zip(relation)
                    .all(|(segment, name)| segment.matches(name))
            })
    }
}

impl<'a> IntoIterator for &'a Rules {
    type Item = &'a ColumnRule;
    type IntoIter = std::slice::Iter<'a, ColumnRule>;

    fn into_iter(self) -> Self::IntoIter {
        self.list.iter()
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_miniglob::{Segment, parse};

    use super::*;
    use crate::privacy::{Entity, Operator};

    /// A rule named `name` over the folded full `key`.
    fn rule(name: &str, key: &str) -> ColumnRule {
        let segments: Vec<Segment> = parse(key, '.').expect("valid key").remove(0);
        ColumnRule {
            name: name.to_owned(),
            item: 0,
            key: segments.try_into().expect("four segments"),
            entity: Entity::Url,
            operator: Operator::Hash,
        }
    }

    /// The name of the first rule matching `key`.
    fn first<'a>(rules: &'a Rules, key: &str) -> Option<&'a str> {
        let key: [String; 4] = key
            .split('.')
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .try_into()
            .expect("four segments");
        rules.first(&key).map(|rule| rule.name.as_str())
    }

    #[test]
    fn the_first_rule_in_file_order_wins() {
        let rules = Rules::new(vec![
            rule("exact", "a.s.users.ssn"),
            rule("all", "*.*.*.ssn"),
            rule("later", "a.s.orders.ssn"),
            rule("tail", "a.s.t.*"),
        ]);
        assert_eq!(first(&rules, "a.s.users.ssn"), Some("exact"));
        assert_eq!(first(&rules, "a.s.orders.ssn"), Some("all"));
        assert_eq!(first(&rules, "b.s.x.ssn"), Some("all"));
        assert_eq!(first(&rules, "a.s.t.email"), Some("tail"));
        assert_eq!(first(&rules, "a.s.users.email"), None);
    }

    #[test]
    fn a_repeated_exact_key_keeps_its_first_rule() {
        let rules = Rules::new(vec![rule("one", "a.s.t.c"), rule("two", "a.s.t.c")]);
        assert_eq!(first(&rules, "a.s.t.c"), Some("one"));
    }

    #[test]
    fn names_matches_exact_and_pattern_relations() {
        let rules = Rules::new(vec![rule("col", "a.s.users.*"), rule("tenants", "a.tenant_*.orders.c")]);
        let relation = |text: &str| -> [String; 3] {
            text.split('.')
                .map(str::to_owned)
                .collect::<Vec<_>>()
                .try_into()
                .expect("three segments")
        };
        assert!(rules.names(&relation("a.s.users")));
        assert!(rules.names(&relation("a.tenant_1.orders")));
        assert!(!rules.names(&relation("a.s.orders")));
    }
}
