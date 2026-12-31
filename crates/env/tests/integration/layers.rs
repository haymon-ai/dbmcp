//! `Layers`: the process env above the env files, in list order.

use std::collections::HashMap;
use std::path::Path;

use dbmcp_env::{Layers, Unset};

fn process(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[track_caller]
fn push(layers: &mut Layers<'_>, path: &str, text: &str) -> Vec<Unset> {
    layers.push(Path::new(path), text).expect("valid env file")
}

#[test]
fn var_reads_process_env_then_the_last_env_file() {
    let process = process(&[("P", "process"), ("E", "")]);
    let mut layers = Layers::new(&process);
    push(&mut layers, "a.env", "P=a\nE=a\nA=a\nB=a\n");
    push(&mut layers, "b.env", "B=b\nC=\n");
    assert_eq!(layers.var("P").as_deref(), Some("process"));
    assert_eq!(
        layers.var("E").as_deref(),
        Some(""),
        "an empty process value is a value"
    );
    assert_eq!(layers.var("A").as_deref(), Some("a"));
    assert_eq!(layers.var("B").as_deref(), Some("b"));
    assert_eq!(
        layers.var("C").as_deref(),
        Some(""),
        "an empty env file value is a value"
    );
    assert_eq!(layers.var("NONE"), None);
}

#[test]
fn variables_hold_the_value_var_returns() {
    let process = process(&[("P", "process"), ("E", "")]);
    let mut layers = Layers::new(&process);
    push(&mut layers, "a.env", "P=a\nE=a\nA=a\nB=a\n");
    push(&mut layers, "b.env", "B=b\nC=\n");
    let variables = layers.variables();
    assert_eq!(variables.len(), 5, "{:?}", variables.keys());
    for (name, value) in &variables {
        assert_eq!(layers.var(name).as_ref(), Some(value), "{name}");
    }
}

#[test]
fn later_env_files_see_earlier_ones_after_process_env() {
    let process = process(&[("P", "process")]);
    let mut layers = Layers::new(&process);
    push(&mut layers, "a.env", "P=a\nA=a\n");
    push(&mut layers, "b.env", "X=${P},${A}\nA\n");
    assert_eq!(layers.var("X").as_deref(), Some("process,a"));
    assert_eq!(
        layers.var("A").as_deref(),
        Some("a"),
        "a bare key inherits from earlier files"
    );
}

#[test]
fn push_returns_the_unset_warnings() {
    let process = process(&[]);
    let mut layers = Layers::new(&process);
    let warnings = push(&mut layers, "/a.env", "A=${NOPE}\n");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

#[test]
fn a_bad_file_is_not_stacked() {
    let process = process(&[]);
    let mut layers = Layers::new(&process);
    let errors = layers.push(Path::new("a.env"), "A=1\nB C=1\n").expect_err("bad key");
    let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(errors, ["line 2: key cannot contain a space"]);
    assert_eq!(layers.var("A"), None, "no line of the bad file is visible");
}

#[test]
fn position_names_the_first_file_read_from_a_path() {
    let process = process(&[]);
    let mut layers = Layers::new(&process);
    push(&mut layers, "a.env", "A=1\n");
    push(&mut layers, "b.env", "B=1\n");
    push(&mut layers, "a.env", "A=2\n");
    assert_eq!(layers.position(Path::new("a.env")), Some(0));
    assert_eq!(layers.position(Path::new("b.env")), Some(1));
    assert_eq!(layers.position(Path::new("c.env")), None);
}

#[test]
fn debug_shows_names_but_no_values() {
    let process = process(&[("P_SECRET", "process-value")]);
    let mut layers = Layers::new(&process);
    push(&mut layers, "/a.env", "F_SECRET=file-value\n");
    let debug = format!("{layers:?}");
    for name in ["P_SECRET", "F_SECRET", "/a.env"] {
        assert!(debug.contains(name), "{name} missing from {debug}");
    }
    for value in ["process-value", "file-value"] {
        assert!(!debug.contains(value), "{value} shown in {debug}");
    }
}
