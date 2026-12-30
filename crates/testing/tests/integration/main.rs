//! No crate that dbmcp-testing depends on may dev-depend on it.
//!
//! Reads the workspace manifests directly: the CI unit job runs the nextest
//! archive without a cargo toolchain, so `cargo metadata` is not available.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

fn manifest(dir: &Path) -> Table {
    let path = dir.join("Cargo.toml");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{} reads: {e}", path.display()));
    text.parse()
        .unwrap_or_else(|e| panic!("{} parses: {e}", path.display()))
}

fn table<'a>(value: &'a Table, key: &str) -> Option<&'a Table> {
    value.get(key).and_then(Value::as_table)
}

/// The workspace members' directories, from `workspace.members` (`dir` or `dir/*`).
fn members(root: &Path, workspace: &Table) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for member in workspace["members"].as_array().expect("a member list") {
        let member = member.as_str().expect("a member path");
        if let Some(parent) = member.strip_suffix("/*") {
            for entry in fs::read_dir(root.join(parent)).expect("the member folder reads") {
                let dir = entry.expect("a folder entry").path();
                if dir.join("Cargo.toml").is_file() {
                    dirs.push(dir);
                }
            }
        } else {
            dirs.push(root.join(member));
        }
    }
    dirs
}

fn path_deps(deps: Option<&Table>, inherited: &Table) -> BTreeSet<String> {
    deps.into_iter()
        .flatten()
        .filter_map(|(key, dep)| {
            let dep = dep.as_table()?;
            let source = if dep.get("workspace").and_then(Value::as_bool) == Some(true) {
                inherited.get(key)?.as_table()?
            } else {
                dep
            };
            source.contains_key("path").then(|| {
                let name = dep.get("package").or_else(|| source.get("package"));
                name.and_then(Value::as_str).unwrap_or(key).to_owned()
            })
        })
        .collect()
}

#[test]
fn no_crate_below_dbmcp_testing_uses_it() {
    let crate_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"));
    let root = crate_dir.ancestors().nth(2).expect("the workspace root");
    let root_manifest = manifest(root);
    let workspace = table(&root_manifest, "workspace").expect("a workspace table");
    let inherited = table(workspace, "dependencies").cloned().unwrap_or_default();

    // Package name -> (normal and build dependencies, dev-dependencies).
    let mut graph = BTreeMap::new();
    for dir in members(root, workspace) {
        let package = manifest(&dir);
        let name = table(&package, "package").expect("a package table")["name"]
            .as_str()
            .expect("a package name")
            .to_owned();
        let mut sections = vec![&package];
        sections.extend(
            table(&package, "target")
                .into_iter()
                .flat_map(|t| t.values().filter_map(Value::as_table)),
        );
        let (mut normal, mut dev) = (BTreeSet::new(), BTreeSet::new());
        for section in sections {
            normal.extend(path_deps(table(section, "dependencies"), &inherited));
            normal.extend(path_deps(table(section, "build-dependencies"), &inherited));
            dev.extend(path_deps(table(section, "dev-dependencies"), &inherited));
        }
        graph.insert(name, (normal, dev));
    }
    assert!(
        graph.contains_key("dbmcp-testing"),
        "dbmcp-testing is a workspace member"
    );

    let mut below = BTreeSet::new();
    let mut todo = vec!["dbmcp-testing".to_owned()];
    while let Some(name) = todo.pop() {
        for dep in graph.get(&name).map(|(normal, _)| normal).into_iter().flatten() {
            if below.insert(dep.clone()) {
                todo.push(dep.clone());
            }
        }
    }
    let offenders: Vec<_> = below
        .iter()
        .filter(|name| graph.get(*name).is_some_and(|(_, dev)| dev.contains("dbmcp-testing")))
        .collect();
    assert!(
        offenders.is_empty(),
        "these crates must not dev-depend on dbmcp-testing: {offenders:?}"
    );
}
