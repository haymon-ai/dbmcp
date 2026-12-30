//! No crate that dbmcp-testing depends on may dev-depend on it.

use std::collections::BTreeSet;
use std::process::Command;

use serde_json::Value;

#[test]
fn no_crate_below_dbmcp_testing_uses_it() {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .expect("cargo metadata runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("cargo metadata is JSON");
    let packages = metadata["packages"].as_array().expect("a package list");
    let deps = |name: &str, kind: Option<&str>| -> BTreeSet<String> {
        packages
            .iter()
            .find(|package| package["name"] == name)
            .map_or_else(BTreeSet::new, |package| {
                package["dependencies"]
                    .as_array()
                    .expect("a dependency list")
                    .iter()
                    .filter(|dep| dep["kind"].as_str() == kind && dep["path"].is_string())
                    .map(|dep| dep["name"].as_str().expect("a name").to_owned())
                    .collect()
            })
    };
    let mut below = BTreeSet::new();
    let mut todo = vec!["dbmcp-testing".to_owned()];
    while let Some(name) = todo.pop() {
        for dep in deps(&name, None) {
            if below.insert(dep.clone()) {
                todo.push(dep);
            }
        }
    }
    let offenders: Vec<_> = below
        .iter()
        .filter(|name| deps(name, Some("dev")).contains("dbmcp-testing"))
        .collect();
    assert!(
        offenders.is_empty(),
        "these crates must not dev-depend on dbmcp-testing: {offenders:?}"
    );
}
