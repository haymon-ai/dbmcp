//! The catalog loop: analyzes a statement, asking the caller for missing relations.

use dbmcp_sql_lineage as lineage;
use dbmcp_sql_lineage::{
    Catalog, Dialect, ExplainForm, Lexical, Lineage, LineageError, Origin, RelationId, StatementKind, WrittenName,
    analyze,
};
use dbmcp_types::{database, privacy};

use crate::catalog::Entry;
use crate::deny;
use crate::dialect::dialect;
use crate::error::{CATALOG_PASSES, Rejection, Variable, reject_lineage};
use crate::plan::{Facts, Names, covers_ruled, plan, touches_ruled};
use crate::planned::{Mode, Planned};
use crate::relation::RelationRef;

/// One statement's lineage analysis, driven by the backend's catalog reads.
///
/// Call [`Analysis::step`] with no entries first, then with an entry for
/// each name the previous step reported missing, until it returns
/// [`Step::Done`]. After [`CATALOG_PASSES`] passes that still miss names it
/// rejects with [`Rejection::CatalogPasses`].
#[derive(Debug)]
pub struct Analysis<'a> {
    /// The statement under analysis.
    sql: &'a str,
    /// The dialect the statement is parsed in.
    dialect: Dialect,
    /// Every entry the backend supplied so far.
    catalog: Catalog,
    /// Passes that reported missing names so far, fetched or not.
    passes: usize,
    /// See [`Analysis::rounds`].
    rounds: u64,
    /// The database names are read against; see [`Analysis::connected_to`].
    database: Option<String>,
    /// See [`Names`].
    names: Names,
    /// The variable the statement reads; see [`Analysis::variable`].
    variable: Option<(Variable, String)>,
}

/// What an analysis step needs next.
#[derive(Debug)]
pub enum Step {
    /// The backend must look up these written names and pass an entry for each.
    ///
    /// Each comes with its dialect's [`RelationRef`]. Names that can name no
    /// relation never come: the analysis records them absent itself.
    Missing(Vec<(WrittenName, RelationRef)>),
    /// The analysis finished.
    Done(Analyzed),
}

/// A statement whose lineage analysis succeeded.
///
/// Only [`Analysis::step`] builds one, so every [`Planned`] comes from an
/// analyzed statement.
#[derive(Debug)]
pub struct Analyzed {
    /// The statement's lineage.
    lineage: Box<Lineage>,
    /// The dialect it was analyzed in.
    dialect: Dialect,
    /// See [`Names`].
    names: Names,
}

impl<'a> Analysis<'a> {
    /// Starts analyzing `sql` as `backend` parses it.
    #[must_use]
    pub fn new(sql: &'a str, backend: database::Backend) -> Self {
        Self {
            sql,
            dialect: dialect(backend),
            catalog: Catalog::new(),
            passes: 0,
            rounds: 0,
            database: None,
            names: Names::default(),
            variable: None,
        }
    }

    /// Returns how many catalog fetches ([`Step::Missing`]) the analysis asked for so far.
    #[must_use]
    pub const fn rounds(&self) -> u64 {
        self.rounds
    }

    /// Records the schema an unqualified `CREATE` lands in; `None` when unknown.
    pub fn creates_in(&mut self, schema: Option<String>) {
        self.names.creation = schema;
    }

    /// Records the database names are read against; `None` when there is none.
    ///
    /// `MySQL` and `MariaDB` pass the default database, which bare names are
    /// in; `PostgreSQL` passes the connected database, the only one a
    /// three-part name may qualify. `SQLite` reads no database.
    pub fn connected_to(&mut self, database: Option<String>) {
        self.database = database;
    }

    /// Records that the server lexes SQL unlike the parser, for `reason`.
    ///
    /// The next step then rejects with [`LineageClass::LexicalMismatch`](crate::LineageClass::LexicalMismatch).
    pub fn mismatch(&mut self, reason: impl Into<String>) {
        self.catalog.set_lexical(Lexical::Mismatch(reason.into()));
    }

    /// Records that the statement reads the variable `name`, as written.
    ///
    /// The next step then rejects with [`Rejection::Variable`].
    pub fn variable(&mut self, kind: Variable, name: impl Into<String>) {
        self.variable = Some((kind, name.into()));
    }

    /// Adds `entries` to the catalog and analyzes the statement again.
    ///
    /// # Errors
    ///
    /// Returns [`Rejection::Variable`] when [`Analysis::variable`] recorded
    /// one; [`Rejection::DeniedRelation`] when a missing name is denied,
    /// before any fetch; [`Rejection::CatalogPasses`] when names are still
    /// missing after [`CATALOG_PASSES`] passes; and the lineage failure's
    /// class otherwise.
    /// Each rejection is logged.
    pub fn step(&mut self, entries: Vec<(WrittenName, Entry)>) -> Result<Step, Rejection> {
        if let Some((kind, name)) = self.variable.take() {
            return Err(Rejection::Variable { kind, name }.logged());
        }
        for (name, entry) in entries {
            // Analysis reads the lineage part; the planner keeps the facts.
            let entry = match entry {
                Entry::Resolved(relation) => {
                    if let (Origin::Query, [_]) = (&name.context, name.parts.as_slice()) {
                        self.names.bare.insert(relation.id.clone());
                    }
                    let resolved = lineage::Entry::Resolved(relation.lineage());
                    self.names.families.insert(relation.id.clone(), relation.family);
                    self.names.facts.insert(
                        relation.id,
                        Facts {
                            columns: relation.columns,
                            triggers: relation.triggers,
                            cascades: relation.cascades,
                        },
                    );
                    resolved
                }
                Entry::Absent => lineage::Entry::Absent,
                Entry::Vacant(id) => lineage::Entry::Vacant(id),
            };
            self.catalog.insert(name, entry);
        }
        loop {
            match analyze(self.sql, self.dialect, &self.catalog) {
                Ok(lineage) => {
                    return Ok(Step::Done(Analyzed {
                        lineage: Box::new(lineage),
                        dialect: self.dialect,
                        names: std::mem::take(&mut self.names),
                    }));
                }
                Err(LineageError::Missing(names)) => {
                    let mut missing = Vec::new();
                    for name in names {
                        match RelationRef::new(self.dialect, self.database.as_deref(), &name) {
                            Some(reference) => missing.push((name, reference)),
                            // It names no relation, so there is nothing to fetch.
                            None => self.catalog.insert(name, lineage::Entry::Absent),
                        }
                    }
                    deny::names(self.dialect, &missing).map_err(Rejection::logged)?;
                    if self.passes == CATALOG_PASSES {
                        return Err(Rejection::CatalogPasses.logged());
                    }
                    self.passes += 1;
                    if !missing.is_empty() {
                        self.rounds += 1;
                        return Ok(Step::Missing(missing));
                    }
                }
                Err(error) => return Err(reject_lineage(&error)),
            }
        }
    }
}

impl Analyzed {
    /// Returns what kind of statement it is.
    #[must_use]
    pub fn statement(&self) -> &StatementKind {
        &self.lineage.statement
    }

    /// Returns the relation a DDL or DML statement targets, if any.
    #[must_use]
    pub fn target(&self) -> Option<&RelationId> {
        self.lineage.target.as_ref()
    }

    /// Plans the statement's output columns under `config`'s column rules.
    ///
    /// Runs every planner gate. `EXPLAIN`, `SHOW`, and `DESCRIBE` redact globally;
    /// a plain [`ExplainForm::Json`] or [`ExplainForm::QueryPlan`] plan touching a
    /// ruled relation is pruned first.
    ///
    /// # Errors
    ///
    /// Returns the first failing gate's [`Rejection`], logged.
    pub fn plan<'c>(&self, config: &'c privacy::Config) -> Result<Planned<'c>, Rejection> {
        let plan = plan(&self.lineage, self.dialect, config, &self.names)?;
        let statement = &self.lineage.statement;
        let touches = touches_ruled(&self.lineage, config, &self.names);
        // `PostgreSQL` runs `CREATE INDEX` outside the planning transaction, where names may rebind.
        let withholds = touches || (self.dialect == Dialect::Postgres && *statement == StatementKind::CreateIndex);
        let mode = match statement {
            StatementKind::Explain(ExplainForm::Json | ExplainForm::QueryPlan, _) if touches => {
                Mode::Pruned(self.dialect)
            }
            StatementKind::Explain(..) | StatementKind::Show(_) | StatementKind::Describe => Mode::Global,
            _ => Mode::Positional(plan),
        };
        // The insert id may be a ruled value of the target; an unknown target may be ruled.
        let hides_insert_id = self
            .lineage
            .target
            .as_ref()
            .is_none_or(|target| covers_ruled(config, &self.names.families, target));
        Ok(Planned::new(mode, config, self.names.families.clone(), withholds).hiding_insert_id(hides_insert_id))
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;

    use dbmcp_sql_lineage::{RelationKind, SourceRef};

    use dbmcp_miniglob::Segment;

    use super::*;
    use crate::{Cascade, CascadeAction, CatalogColumn, Family, Member, Process, Relation};
    use crate::{LineageClass, Unfit};

    /// A visible column with every write fact `true`.
    fn column(name: &str) -> CatalogColumn {
        CatalogColumn {
            name: name.into(),
            star_visible: true,
            default: true,
            generated: true,
            on_update: true,
            composite: None,
        }
    }

    /// A relation with triggers and every write fact `true`, no view body, family, or cascades.
    fn relation(id: RelationId, kind: RelationKind, columns: &[&str]) -> Relation {
        Relation {
            id,
            kind,
            columns: columns.iter().map(|name| column(name)).collect(),
            view_sql: None,
            family: Family::default(),
            triggers: true,
            cascades: Vec::new(),
        }
    }

    /// Answers every missing name with `shop.public.<last part>`, columns `a` and `b`.
    fn table(name: &WrittenName) -> Entry {
        let last = &name.parts.last().expect("a written name has parts").value;
        let id = RelationId::new("shop", "public", last.as_str());
        Entry::Resolved(relation(id, RelationKind::Table, &["a", "b"]))
    }

    /// Analyzes `sql`, creating in `creation` and resolving names with `entry`.
    fn analyzed_with(
        backend: database::Backend,
        sql: &str,
        creation: Option<&str>,
        entry: impl Fn(&WrittenName) -> Entry,
    ) -> Analyzed {
        let mut analysis = Analysis::new(sql, backend);
        analysis.connected_to(Some("app".into()));
        analysis.creates_in(creation.map(Into::into));
        drive(&mut analysis, entry).expect("analysis")
    }

    /// Steps `analysis` to its end, answering each missing name with `entry`.
    fn drive(analysis: &mut Analysis<'_>, entry: impl Fn(&WrittenName) -> Entry) -> Result<Analyzed, Rejection> {
        let mut entries = Vec::new();
        loop {
            match analysis.step(entries)? {
                Step::Missing(names) => {
                    entries = names
                        .into_iter()
                        .map(|(name, _)| {
                            let entry = entry(&name);
                            (name, entry)
                        })
                        .collect();
                }
                Step::Done(analyzed) => return Ok(analyzed),
            }
        }
    }

    /// Analyzes `sql` on `backend`, resolving every missing name with [`table`].
    fn analyzed_on(backend: database::Backend, sql: &str) -> Analyzed {
        analyzed_with(backend, sql, Some("public"), table)
    }

    /// Analyzes `sql` on `PostgreSQL`.
    fn analyzed(sql: &str) -> Analyzed {
        analyzed_on(database::Backend::Postgres, sql)
    }

    /// A rule on `shop.public.t.a` with `mask` as `US_SSN`.
    fn rule() -> privacy::ColumnRule {
        privacy::ColumnRule {
            name: "r".into(),
            item: 0,
            key: ["shop", "public", "t", "a"].map(Segment::exact),
            entity: dbmcp_types::privacy::Entity::UsSsn,
            operator: privacy::Operator::Mask,
        }
    }

    /// A config holding `rule` alone.
    fn ruled_by(rule: privacy::ColumnRule) -> privacy::Config {
        privacy::Config {
            rules: privacy::Rules::new(vec![rule]),
            ..privacy::Config::default()
        }
    }

    /// A config ruling `shop.public.t.a` with `mask` as `US_SSN`.
    fn ruled() -> privacy::Config {
        ruled_by(rule())
    }

    #[test]
    fn missing_names_reject_after_the_pass_cap() {
        let mut analysis = Analysis::new("SELECT a FROM t", database::Backend::Sqlite);
        for _ in 0..CATALOG_PASSES {
            assert_matches!(analysis.step(Vec::new()), Ok(Step::Missing(_)));
        }
        assert_eq!(analysis.step(Vec::new()).expect_err("cap"), Rejection::CatalogPasses);
        assert_eq!(analysis.rounds(), 16);
    }

    #[test]
    fn names_that_name_no_relation_are_absent_without_a_fetch() {
        for (backend, sql) in [
            (database::Backend::Mysql, "SELECT a FROM t"),
            (database::Backend::Sqlite, "SELECT a FROM a.b.t"),
        ] {
            let mut analysis = Analysis::new(sql, backend);
            assert_eq!(
                analysis.step(Vec::new()).expect_err("unresolved"),
                Rejection::Lineage(LineageClass::UnresolvedRelation),
                "{sql}"
            );
            assert_eq!(analysis.rounds(), 0, "{sql}");
        }
    }

    #[test]
    fn rounds_count_each_catalog_fetch() {
        let entry = |name: &WrittenName| match name.parts.last().map(|part| part.value.as_str()) {
            Some("v") => Entry::Resolved(Relation {
                view_sql: Some("SELECT a FROM t".into()),
                ..relation(RelationId::new("shop", "public", "v"), RelationKind::View, &["a"])
            }),
            _ => table(name),
        };
        let cases: [(&str, Option<Rejection>, u64); 5] = [
            ("SELECT 1", None, 0),
            ("SELECT a FROM t", None, 1),
            ("SELECT a FROM v", None, 2),
            (
                "SELECT * FROM pg_stats",
                Some(Rejection::DeniedRelation {
                    relation: "pg_stats".into(),
                }),
                0,
            ),
            ("SELECT z FROM t", Some(Rejection::Lineage(LineageClass::Column)), 1),
        ];
        for (sql, rejection, rounds) in cases {
            let mut analysis = Analysis::new(sql, database::Backend::Postgres);
            analysis.connected_to(Some("app".into()));
            assert_eq!(drive(&mut analysis, entry).err(), rejection, "{sql}");
            assert_eq!(analysis.rounds(), rounds, "{sql}");
        }
    }

    #[test]
    fn supplied_entries_finish_the_analysis() {
        let analyzed = analyzed("SELECT a, b FROM t");
        assert_eq!(*analyzed.statement(), StatementKind::Query);
        assert_eq!(analyzed.target(), None);
    }

    #[test]
    fn a_lexical_mismatch_rejects() {
        let mut analysis = Analysis::new("SELECT 1", database::Backend::Mysql);
        analysis.mismatch("NO_BACKSLASH_ESCAPES differs");
        assert_eq!(
            analysis.step(Vec::new()).expect_err("mismatch"),
            Rejection::Lineage(LineageClass::LexicalMismatch)
        );
    }

    #[test]
    fn a_variable_rejects_with_its_kind_and_name() {
        let cases = [
            (
                Variable::System,
                "@@warning_count",
                r#"column policy: system variable "@@warning_count" is refused while column rules exist (it reports state outside the statement)"#,
            ),
            (
                Variable::User,
                "@x",
                r#"column policy: user variable "@x" is refused while column rules exist (it carries values between statements)"#,
            ),
        ];
        for (kind, name, message) in cases {
            let mut analysis = Analysis::new("SELECT 1", database::Backend::Mysql);
            analysis.variable(kind, name);
            let rejection = analysis.step(Vec::new()).expect_err(name);
            assert_eq!(rejection.to_string(), message);
            assert_eq!(rejection.gate(), privacy::Gate::Variable);
        }
    }

    /// The origin `shop.public.t.a` at `position`.
    fn ruled_origin(position: usize) -> (usize, RelationId, Option<String>) {
        (position, RelationId::new("shop", "public", "t"), Some("a".into()))
    }

    #[test]
    fn queries_plan_by_position() {
        let config = ruled();
        let mut planned = analyzed("SELECT a, b FROM t").plan(&config).expect("plan");
        let names = ["a", "b"].map(String::from);
        assert_eq!(planned.check_first(&names, [ruled_origin(0)]), Ok(()));
        assert_eq!(planned.check_first(&names, [ruled_origin(1)]), Err(Unfit::Unplanned(1)));
    }

    #[test]
    fn explain_show_and_describe_plan_globally() {
        let config = ruled();
        let names = ["x", "y", "z"].map(String::from);
        for sql in ["EXPLAIN SELECT b FROM u", "SHOW TABLES", "DESCRIBE u"] {
            let mut planned = analyzed_on(database::Backend::Mysql, sql).plan(&config).expect("plan");
            assert_eq!(planned.check_first(&names, [ruled_origin(0)]), Ok(()), "{sql}");
        }
    }

    /// Plans `analyzed` under [`ruled`] and redacts one `PostgreSQL` plan holding a `Filter`.
    async fn explain_output(analyzed: &Analyzed) -> Vec<serde_json::Value> {
        let config = ruled();
        let redactor = dbmcp_privacy::Redactor::from_config(
            Some(&config),
            &Process::from_configs([&config]).expect("process state"),
        )
        .expect("builds")
        .expect("configured");
        let plan = serde_json::json!([{"Plan": {"Node Type": "Seq Scan", "Filter": "(b = 'x')"}}]);
        analyzed
            .plan(&config)
            .expect("plan")
            .redact(&redactor, vec!["QUERY PLAN".into()], vec![vec![plan]])
            .await
            .expect("redacts")
    }

    #[tokio::test]
    async fn only_plain_explain_of_ruled_relations_prunes() {
        let config = ruled();
        let pruned = serde_json::json!([{"QUERY PLAN": [{"Plan": {"Node Type": "Seq Scan"}}]}]);
        let kept = serde_json::json!([{"QUERY PLAN": [{"Plan": {"Node Type": "Seq Scan", "Filter": "(b = 'x')"}}]}]);
        let ruled = analyzed("EXPLAIN (FORMAT JSON) SELECT b FROM t");
        assert!(ruled.plan(&config).expect("plan").prunes());
        assert_eq!(explain_output(&ruled).await, pruned.as_array().expect("array").clone());
        for sql in [
            "EXPLAIN (FORMAT JSON) SELECT b FROM u",
            "EXPLAIN (ANALYZE, FORMAT JSON) SELECT b FROM u",
        ] {
            let unruled = analyzed(sql);
            assert!(!unruled.plan(&config).expect("plan").prunes(), "{sql}");
            assert_eq!(
                explain_output(&unruled).await,
                kept.as_array().expect("array").clone(),
                "{sql}"
            );
        }
    }

    #[test]
    fn statements_touching_a_ruled_relation_withhold_errors() {
        let config = ruled();
        let ruled = analyzed("SELECT b FROM t").plan(&config).expect("plan");
        assert_eq!(ruled.withheld(Some("23505")), Some("23505"));
        let other = analyzed("SELECT b FROM u").plan(&config).expect("plan");
        assert_eq!(other.withheld(Some("23505")), None);
    }

    /// The insert id the plan of `sql` on `MySQL` keeps when the database reported 7.
    fn reported_insert_id(sql: &str, config: &privacy::Config) -> Option<u64> {
        let planned = analyzed_on(database::Backend::Mysql, sql).plan(config).expect("plan");
        planned.insert_id(Some(7))
    }

    #[test]
    fn writes_to_a_ruled_table_hide_the_insert_id() {
        let config = ruled();
        assert_eq!(reported_insert_id("INSERT INTO t (b) VALUES (1)", &config), None);
    }

    #[test]
    fn writes_to_an_unruled_table_keep_the_insert_id() {
        let config = ruled();
        for sql in ["INSERT INTO u (b) VALUES (1)", "INSERT INTO u (b) SELECT b FROM t"] {
            assert_eq!(reported_insert_id(sql, &config), Some(7), "{sql}");
        }
    }

    #[test]
    fn statements_without_a_target_hide_the_insert_id() {
        let config = ruled();
        assert_eq!(reported_insert_id("SELECT b FROM u", &config), None);
    }

    #[test]
    fn every_postgres_create_index_withholds_errors() {
        let config = ruled();
        let index = "CREATE INDEX i ON u (a)";
        let postgres = analyzed(index).plan(&config).expect("plan");
        assert_eq!(postgres.withheld(Some("23505")), Some("23505"));
        let other = analyzed_on(database::Backend::Sqlite, index);
        assert_eq!(other.plan(&config).expect("plan").withheld(Some("23505")), None);
    }

    #[test]
    fn bare_query_names_feed_the_create_target_gate() {
        let config = privacy::Config::default();
        let plans = |sql, creation, entry: fn(&WrittenName) -> Entry| {
            analyzed_with(database::Backend::Postgres, sql, creation, entry)
                .plan(&config)
                .is_ok()
        };
        let vacant = |name: &WrittenName| match name.parts.last().map(|part| part.value.as_str()) {
            Some("c") => Entry::Vacant(RelationId::new("shop", "app", "c")),
            _ => table(name),
        };
        let bare = "CREATE TABLE c AS SELECT a FROM t";
        assert!(!plans(bare, Some("app"), table));
        assert!(plans(bare, Some("app"), vacant));
        assert!(plans("CREATE TABLE public.c AS SELECT a FROM t", Some("app"), table));
    }

    /// The relation the first step of `sql` on `backend` denies, if any.
    fn denied_first(backend: database::Backend, sql: &str) -> Option<String> {
        let mut analysis = Analysis::new(sql, backend);
        analysis.connected_to(Some("app".into()));
        match analysis.step(Vec::new()) {
            Err(Rejection::DeniedRelation { relation }) => Some(relation),
            Ok(Step::Missing(_)) => None,
            other => panic!("{sql}: unexpected step {other:?}"),
        }
    }

    #[test]
    fn denied_written_names_reject_before_the_fetch() {
        let cases = [
            (
                database::Backend::Mysql,
                "SELECT * FROM mysql.help_topic",
                "mysql.help_topic",
            ),
            (
                database::Backend::Mariadb,
                "SELECT * FROM MySQL.Help_Topic",
                "MySQL.Help_Topic",
            ),
            (
                database::Backend::Mysql,
                "SELECT * FROM `mysql`.`help_topic`",
                "mysql.help_topic",
            ),
            (
                database::Backend::Mysql,
                "SELECT * FROM information_schema.innodb_locks",
                "information_schema.innodb_locks",
            ),
            (database::Backend::Postgres, "SELECT * FROM pg_stats", "pg_stats"),
            (
                database::Backend::Postgres,
                "SELECT * FROM pg_catalog.pg_stats",
                "pg_catalog.pg_stats",
            ),
            (
                database::Backend::Postgres,
                "SELECT * FROM \"x\ny\".pg_stats",
                "x\ny.pg_stats",
            ),
            (
                database::Backend::Sqlite,
                "SELECT * FROM main.sqlite_stat1",
                "main.sqlite_stat1",
            ),
        ];
        for (backend, sql, relation) in cases {
            assert_eq!(denied_first(backend, sql).as_deref(), Some(relation), "{sql}");
        }
    }

    #[test]
    fn bare_mysql_names_reject_in_the_default_database() {
        for backend in [database::Backend::Mysql, database::Backend::Mariadb] {
            let mut analysis = Analysis::new("SELECT * FROM help_topic", backend);
            analysis.connected_to(Some("mysql".into()));
            assert_eq!(
                analysis.step(Vec::new()).expect_err("denied"),
                Rejection::DeniedRelation {
                    relation: "help_topic".into()
                }
            );
        }
    }

    #[test]
    fn bare_names_in_a_view_body_reject_in_the_view_schema() {
        let mut analysis = Analysis::new("SELECT name FROM v", database::Backend::Mysql);
        analysis.connected_to(Some("app".into()));
        let Ok(Step::Missing(names)) = analysis.step(Vec::new()) else {
            panic!("the view is missing first");
        };
        let view = Relation {
            view_sql: Some("SELECT name FROM help_topic".into()),
            ..relation(RelationId::new("def", "mysql", "v"), RelationKind::View, &["name"])
        };
        let entries = names
            .into_iter()
            .map(|(name, _)| (name, Entry::Resolved(view.clone())))
            .collect();
        assert_eq!(
            analysis.step(entries).expect_err("denied"),
            Rejection::DeniedRelation {
                relation: "help_topic".into()
            }
        );
    }

    #[test]
    fn names_the_deny_tables_cannot_match_unresolved_are_fetched() {
        for sql in ["SELECT * FROM help_topic", "SELECT * FROM app.mysql_notes"] {
            assert_eq!(denied_first(database::Backend::Mysql, sql), None, "{sql}");
        }
    }

    #[test]
    fn denied_names_in_a_view_body_reject_in_the_next_round() {
        let mut analysis = Analysis::new("SELECT host FROM v", database::Backend::Mysql);
        analysis.connected_to(Some("app".into()));
        let Ok(Step::Missing(names)) = analysis.step(Vec::new()) else {
            panic!("the view is missing first");
        };
        let view = Relation {
            view_sql: Some("SELECT host FROM mysql.user".into()),
            ..relation(RelationId::new("def", "app", "v"), RelationKind::View, &["host"])
        };
        let entries = names
            .into_iter()
            .map(|(name, _)| (name, Entry::Resolved(view.clone())))
            .collect();
        assert_eq!(
            analysis.step(entries).expect_err("denied"),
            Rejection::DeniedRelation {
                relation: "mysql.user".into()
            }
        );
    }

    /// Answers `t` with a parent of `t_1` and every other name with [`table`].
    fn parent(name: &WrittenName) -> Entry {
        let Entry::Resolved(relation) = table(name) else {
            unreachable!("table resolves");
        };
        if relation.id.name != "t" {
            return Entry::Resolved(relation);
        }
        let child = RelationId::new("shop", "public", "t_1");
        let family = Family {
            partitioned: true,
            ancestors: BTreeSet::new(),
            descendants: vec![Member {
                id: child,
                partitioned: false,
                ancestors: BTreeSet::from([relation.id.clone()]),
            }],
        };
        Entry::Resolved(Relation { family, ..relation })
    }

    /// A config ruling `shop.public.t_1.a` with `mask` as `US_SSN`.
    fn child_ruled() -> privacy::Config {
        let mut rule = rule();
        rule.key[2] = Segment::exact("t_1");
        ruled_by(rule)
    }

    #[test]
    fn resolved_families_reach_the_plan() {
        let config = child_ruled();
        let analyzed = analyzed_with(
            database::Backend::Postgres,
            "SELECT a, b FROM t",
            Some("public"),
            parent,
        );
        let mut planned = analyzed.plan(&config).expect("plan");
        let names = ["a", "b"].map(String::from);
        let parent = RelationId::new("shop", "public", "t");
        assert_eq!(
            planned.check_first(&names, [(1, parent.clone(), Some("a".into()))]),
            Err(Unfit::Unplanned(1))
        );
        assert_eq!(
            planned.check_first(&names, [(1, parent.clone(), None)]),
            Err(Unfit::Unplanned(1))
        );
        assert_eq!(planned.check_first(&names, [(0, parent, Some("a".into()))]), Ok(()));
        assert_eq!(planned.withheld(Some("23505")), Some("23505"));
    }

    /// A config hashing `shop.public.<table>.a` as `EMAIL_ADDRESS`.
    fn hashed(table: &str) -> privacy::Config {
        let mut rule = rule();
        rule.key[2] = Segment::exact(table);
        rule.operator = privacy::Operator::Hash;
        rule.entity = privacy::Entity::EmailAddress;
        ruled_by(rule)
    }

    /// Answers every name like [`table`], with fact-free columns and `relation` applied.
    fn described(name: &WrittenName, relation: fn(Relation) -> Relation) -> Entry {
        let Entry::Resolved(mut resolved) = table(name) else {
            unreachable!("table resolves");
        };
        for column in &mut resolved.columns {
            (column.default, column.generated, column.on_update) = (false, false, false);
        }
        Entry::Resolved(relation(resolved))
    }

    #[test]
    fn fail_closed_relations_refuse_writes_while_hash_rules_exist() {
        let config = hashed("t");
        let sql = "UPDATE t SET b = 1";
        let plan = |relation: fn(Relation) -> Relation| {
            analyzed_with(database::Backend::Postgres, sql, Some("public"), |name| {
                described(name, relation)
            })
            .plan(&config)
            .map(|_| ())
        };
        assert_eq!(
            plan(|relation| relation),
            Err(Rejection::Trigger {
                relation: "public.t".into()
            })
        );
        assert_eq!(
            plan(|relation| Relation {
                triggers: false,
                ..relation
            }),
            Ok(())
        );
    }

    #[test]
    fn resolved_cascades_reach_the_plan() {
        let config = hashed("c");
        let plan = |sql| {
            analyzed_with(database::Backend::Postgres, sql, Some("public"), |name| {
                described(name, |relation| {
                    let cascade = Cascade {
                        parent: SourceRef::new(relation.id.clone(), "b"),
                        child: SourceRef::new(RelationId::new("shop", "public", "c"), "a"),
                        action: CascadeAction::Default,
                        on_delete: false,
                        triggers: false,
                    };
                    Relation {
                        triggers: false,
                        cascades: vec![cascade],
                        ..relation
                    }
                })
            })
            .plan(&config)
            .map(|_| ())
        };
        assert_eq!(
            plan("UPDATE t SET b = 1"),
            Err(Rejection::Computed {
                column: "public.c.a".into()
            })
        );
        assert_eq!(plan("UPDATE t SET a = 1"), Ok(()));
    }
}
