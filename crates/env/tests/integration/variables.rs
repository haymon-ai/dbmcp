//! `variables` and `is_reference`: the names a template reads, by the grammar `substitute` resolves.

use std::collections::BTreeSet;

use dbmcp_env::{MAX_DEPTH, TemplateError, is_reference, substitute, variables};

#[track_caller]
fn names(template: &str) -> Vec<String> {
    variables(template).expect(template).into_iter().collect()
}

#[test]
fn every_reference_form_is_read() {
    assert_eq!(
        names("$A-x ${B} ${C:-d} ${D-d} ${E:+a} ${F+a} ${G:?e} ${H?e}"),
        ["A", "B", "C", "D", "E", "F", "G", "H"]
    );
}

#[test]
fn every_branch_is_read() {
    assert_eq!(
        names("${A:-${B:+$C}} ${D:?need ${E}} ${F-x}${G}"),
        ["A", "B", "C", "D", "E", "F", "G"]
    );
}

#[test]
fn text_after_the_first_closing_brace_is_read() {
    assert_eq!(names("${A:-x}y${B}}"), ["A", "B"]);
}

#[test]
fn literal_dollars_read_nothing() {
    for template in ["", "plain", "$$A", "$${A}", "a $ b", "$1", "$}", "^REGEX$"] {
        assert_eq!(variables(template), Ok(BTreeSet::new()), "{template}");
    }
}

#[test]
fn names_follow_the_grammar() {
    assert_eq!(names("$_a1.b ${Z9_}x $A-B"), ["A", "Z9_", "_a1"]);
}

#[test]
fn a_malformed_template_is_refused() {
    for template in [
        "${",
        "${}",
        "${ A}",
        "${1}",
        "${A!}",
        "${A:-x",
        "${A:-${ }}",
        "${A?${}}",
    ] {
        assert_eq!(variables(template), Err(TemplateError::Invalid), "{template}");
    }
}

#[test]
fn a_reference_is_one_variable_and_nothing_else() {
    for text in ["${A}", "${_a1}", "$A", "$_"] {
        assert!(is_reference(text), "{text}");
    }
    for text in [
        "", "A", "${}", "${1}", "$1", "${A:-x}", "${A-x}", "${A:?}", "${A}x", "x${A}", "${A}${B}", "$A-x", "$$A",
        "${A }", "${A",
    ] {
        assert!(!is_reference(text), "{text}");
    }
}

#[test]
fn a_long_line_of_references_is_read() {
    assert_eq!(names(&"${A-x}".repeat(100_000)), ["A"]);
    assert_eq!(names(&"${A-{x}}".repeat(100_000)), ["A"]);
}

#[test]
fn a_nest_is_read_to_the_depth_limit() {
    let nest = |levels: usize| "${A-".repeat(levels) + &"}".repeat(levels);
    assert_eq!(names(&nest(MAX_DEPTH)), ["A"]);
    assert_eq!(variables(&nest(MAX_DEPTH + 1)), Err(TemplateError::Invalid));
    assert_eq!(variables(&nest(20_000)), Err(TemplateError::Invalid));
}

#[test]
fn an_error_in_a_branch_substitute_skips_is_refused() {
    let template = "${SECRET}${ALLOWED:-${}}";
    let lookup = |name: &str| Some(name.to_lowercase());
    assert_eq!(variables(template), Err(TemplateError::Invalid));
    assert_eq!(
        substitute(template, &lookup, &mut Vec::new()).as_deref(),
        Ok("secretallowed")
    );
}
