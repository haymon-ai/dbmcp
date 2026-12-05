//! Column rules, indexed by exact key.

use std::collections::HashMap;

use super::ColumnRule;

/// Column rules in file order; the first match wins.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    list: Vec<ColumnRule>,
    /// The first rule per all-exact key.
    exact: HashMap<[String; 4], usize>,
    /// Rules holding a pattern segment, in file order.
    patterns: Vec<usize>,
}

impl Rules {
    /// Indexes `list`, kept in its order.
    #[must_use]
    pub fn new(list: Vec<ColumnRule>) -> Self {
        let mut exact = HashMap::new();
        let mut patterns = Vec::new();
        for (index, rule) in list.iter().enumerate() {
            match rule.key.each_ref().map(|segment| segment.as_exact()) {
                [Some(catalog), Some(schema), Some(table), Some(column)] => {
                    exact
                        .entry([catalog, schema, table, column].map(str::to_owned))
                        .or_insert(index);
                }
                _ => patterns.push(index),
            }
        }
        Self { list, exact, patterns }
    }

    /// Iterates the rules in file order.
    pub fn iter(&self) -> std::slice::Iter<'_, ColumnRule> {
        self.list.iter()
    }

    /// Reports whether there are no rules.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Reports whether any rule's key holds a pattern.
    #[must_use]
    pub fn has_wildcard(&self) -> bool {
        !self.patterns.is_empty()
    }

    /// Returns the first rule matching a folded `catalog.schema.table.column`.
    ///
    /// Only pattern rules listed before the exact hit are tried.
    #[must_use]
    pub fn first(&self, key: &[String; 4]) -> Option<&ColumnRule> {
        let exact = self.exact.get(key).copied();
        self.patterns
            .iter()
            .copied()
            .take_while(|&index| exact.is_none_or(|exact| index < exact))
            .find(|&index| self.list[index].matches(key))
            .or(exact)
            .map(|index| &self.list[index])
    }

    /// Reports whether any rule names a column of a folded relation.
    #[must_use]
    pub fn names(&self, relation: &[String; 3]) -> bool {
        self.list.iter().any(|rule| rule.on(relation))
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

    /// Splits a dotted, folded name into its `N` parts.
    fn dotted<const N: usize>(text: &str) -> [String; N] {
        let parts: Vec<String> = text.split('.').map(str::to_owned).collect();
        parts.try_into().expect("N parts")
    }

    /// A rule named `name` over the full `key`.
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
        rules.first(&dotted(key)).map(|rule| rule.name.as_str())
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
        assert!(rules.has_wildcard());
    }

    #[test]
    fn a_repeated_exact_key_keeps_its_first_rule() {
        let rules = Rules::new(vec![rule("one", "a.s.t.c"), rule("two", "a.s.t.c")]);
        assert_eq!(first(&rules, "a.s.t.c"), Some("one"));
        assert!(!rules.has_wildcard());
    }

    #[test]
    fn names_matches_exact_and_pattern_relations() {
        let rules = Rules::new(vec![rule("col", "a.s.users.*"), rule("tenants", "a.tenant_*.orders.c")]);
        assert!(rules.names(&dotted("a.s.users")));
        assert!(rules.names(&dotted("a.tenant_1.orders")));
        assert!(!rules.names(&dotted("a.s.orders")));
    }
}
