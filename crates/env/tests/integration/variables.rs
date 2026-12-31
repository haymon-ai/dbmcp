//! `variables`, `is_reference` and `literal`: what a template reads, by the grammar `substitute` resolves.

use std::collections::BTreeSet;

use dbmcp_env::{MAX_DEPTH, TemplateError, is_reference, literal, substitute, variables};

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
    assert_eq!(names("$_a1.b ${Z9_}x"), ["Z9_", "_a1"]);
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
    assert_eq!(names(&"${A-{x}}".repeat(100_000)), ["A"]);
}

#[test]
fn a_nest_is_read_to_the_depth_limit() {
    let nest = |levels: usize| "${A-".repeat(levels) + &"}".repeat(levels);
    assert_eq!(names(&nest(MAX_DEPTH)), ["A"]);
    assert_eq!(variables(&nest(MAX_DEPTH + 1)), Err(TemplateError::Invalid));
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

#[test]
fn literal_is_the_text_every_env_gives() {
    for (template, text) in [
        ("", ""),
        ("plain", "plain"),
        ("a$$b", "a$b"),
        ("$${X}", "${X}"),
        ("5$", "5$"),
    ] {
        assert_eq!(literal(template, &|_| false), Ok(Some(text.to_owned())), "{template}");
    }
    for template in ["$X", "a${X}", "${X:-b}", "${X:?set it}", "$$${X+b}"] {
        assert_eq!(literal(template, &|_| false), Ok(None), "{template}");
    }
}

#[test]
fn literal_refuses_only_what_every_env_refuses() {
    for template in ["${", "a${1}", "${X}${"] {
        assert_eq!(literal(template, &|_| false), Err(TemplateError::Invalid), "{template}");
    }
    // A set variable skips the malformed default.
    let template = "${X:-${1}}";
    assert_eq!(
        substitute(template, &|_| Some("x".into()), &mut Vec::new()),
        Ok("x".into())
    );
    assert_eq!(literal(template, &|_| false), Ok(None));
}

#[test]
fn literal_resolves_the_names_that_are_never_set() {
    let literal = |template| literal(template, &|name| name.starts_with("NO_"));
    for (template, text) in [
        ("a${NO_X}$NO_Y", "a"),
        ("${NO_X:-b}", "b"),
        ("${NO_X-${NO_Y-c}}", "c"),
        ("${NO_X:+${A}}", ""),
    ] {
        assert_eq!(literal(template), Ok(Some(text.to_owned())), "{template}");
    }
    for template in ["${NO_X}${A}", "${NO_X:-${A}}", "${A:-${NO_X?}}"] {
        assert_eq!(literal(template), Ok(None), "{template}");
    }
    for template in ["${NO_X:?set it}", "${A}${NO_X?set it}"] {
        assert_eq!(
            literal(template),
            Err(TemplateError::MissingRequired {
                name: "NO_X".into(),
                reason: "set it".into()
            }),
            "{template}"
        );
    }
    assert_eq!(literal("${NO_X:-${}"), Err(TemplateError::Invalid));
}
