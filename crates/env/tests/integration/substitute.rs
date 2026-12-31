//! `substitute`: every reference form, the error texts, and the unset report.

use dbmcp_env::{MAX_DEPTH, TemplateError, substitute};

fn defaults(name: &str) -> Option<String> {
    match name {
        "FOO" => Some("first".into()),
        "BAR" => Some(String::new()),
        "JSON" => Some(r#"{"json":2}"#.into()),
        _ => None,
    }
}

fn sub(template: &str) -> Result<String, TemplateError> {
    substitute(template, &defaults, &mut Vec::new())
}

#[track_caller]
fn ok(template: &str, expected: &str) {
    assert_eq!(sub(template).as_deref(), Ok(expected), "{template}");
}

#[track_caller]
fn err(template: &str, expected: &str) {
    assert_eq!(sub(template).expect_err(template).to_string(), expected, "{template}");
}

#[test]
fn escaped_and_literal_dollars() {
    ok("$${foo}", "${foo}");
    ok("foo", "foo");
    for template in ["a $ string", "^REGEX$", "$}", "$"] {
        ok(template, template);
    }
}

#[test]
fn invalid_templates() {
    for template in ["${", "${}", "${ }", "${ foo}", "${foo }", "${foo!}"] {
        assert_eq!(sub(template), Err(TemplateError::Invalid), "{template}");
    }
}

#[test]
fn plain_references() {
    ok("$FOO-bar", "first-bar");
    ok("This ${missing} var", "This  var");
    ok("This ${BAR} var", "This  var");
    ok("This $FOO var", "This first var");
    ok("This ${FOO} var", "This first var");
}

#[test]
fn defaults_and_alternates() {
    ok("ok ${missing:-def}", "ok def");
    ok("ok ${missing-def}", "ok def");
    ok("ok ${BAR:-def}", "ok def");
    ok("ok ${FOO:-def}", "ok first");
    ok("ok ${BAR-def}", "ok ");
    ok("ok ${UNSET_VAR:+presence_value}", "ok ");
    ok("ok ${UNSET_VAR+presence_value}", "ok ");
    ok("ok ${FOO:+presence_value}", "ok presence_value");
    ok("ok ${FOO+presence_value}", "ok presence_value");
    ok("ok ${BAR+presence_value}", "ok presence_value");
    ok("ok ${BAR:+presence_value}", "ok ");
    ok("ok ${BAR:-/non:-alphanumeric}", "ok /non:-alphanumeric");
}

#[test]
fn outer_text_does_not_interfere() {
    for (template, expected) in [
        ("-ok ${BAR:-defaultValue}", "-ok defaultValue"),
        ("+ok ${UNSET:-${BAR-defaultValue}}", "+ok "),
        ("-ok ${FOO:-defaultValue}", "-ok first"),
        (":-ok ${UNSET-defaultValue}", ":-ok defaultValue"),
        (":-ok ${BAR-defaultValue}", ":-ok "),
        (":?ok ${BAR-defaultValue}", ":?ok "),
        (":?ok ${BAR:-defaultValue}", ":?ok defaultValue"),
        (":+ok ${BAR:-defaultValue}", ":+ok defaultValue"),
        ("+ok ${BAR-defaultValue}", "+ok "),
        ("?ok ${BAR:-defaultValue}", "?ok defaultValue"),
    ] {
        ok(template, expected);
    }
}

#[test]
fn nested_expansion_in_defaults() {
    for (template, expected) in [
        ("ok ${UNSET_VAR-$FOO}", "ok first"),
        ("ok ${UNSET_VAR-${FOO}}", "ok first"),
        ("ok ${UNSET_VAR-${FOO} ${FOO}}", "ok first first"),
        ("ok ${BAR:-$FOO}", "ok first"),
        ("ok ${BAR:-${FOO}}", "ok first"),
        ("ok ${BAR:-${FOO} ${FOO}}", "ok first first"),
        ("ok ${BAR+$FOO}", "ok first"),
        ("ok ${BAR+$FOO ${FOO:+second}}", "ok first second"),
        ("ok ${SUBDOMAIN:-redis}.${FOO:?}", "ok redis.first"),
    ] {
        ok(template, expected);
    }
}

#[test]
fn required_variables() {
    let missing = "required variable UNSET_VAR is missing a value";
    err(
        "not ok ${UNSET_VAR:?Mandatory Variable Unset}",
        &format!("{missing}: Mandatory Variable Unset"),
    );
    err(
        "not ok ${BAR:?Mandatory Variable Empty}",
        "required variable BAR is missing a value: Mandatory Variable Empty",
    );
    err("not ok ${UNSET_VAR:?}", missing);
    err(
        "not ok ${UNSET_VAR?Mandatory Variable Unset}",
        &format!("{missing}: Mandatory Variable Unset"),
    );
    err("not ok ${UNSET_VAR?}", missing);
    err(
        "not ok ${UNSET_VAR:?Mandatory Variable ${FOO}}",
        &format!("{missing}: Mandatory Variable ${{FOO}}"),
    );
    err(
        "not ok ${UNSET_VAR?Mandatory Variable ${FOO}}",
        &format!("{missing}: Mandatory Variable ${{FOO}}"),
    );
    ok("ok ${FOO:?err}", "ok first");
    ok("ok ${FOO?err}", "ok first");
    ok("ok ${BAR?err}", "ok ");
}

#[test]
fn first_operator_wins() {
    err(
        "${UNSET_VAR?bar-baz}",
        "required variable UNSET_VAR is missing a value: bar-baz",
    );
    ok("${UNSET_VAR-myerror?msg}", "myerror?msg");
    ok("${FOO?bar-baz}", "first");
    ok("${BAR:-default_value_for_empty_var}", "default_value_for_empty_var");
    ok(
        "${UNSET_VAR-default_value_for_unset_var}",
        "default_value_for_unset_var",
    );
}

#[test]
fn curly_brace_defaults() {
    for template in [r#"ok ${missing:-{"json":1}}"#, r#"ok ${missing-{"json":1}}"#] {
        ok(template, r#"ok {"json":1}"#);
    }
    for template in [r#"ok ${JSON:-{"json":1}}"#, r#"ok ${JSON-{"json":1}}"#] {
        ok(template, r#"ok {"json":2}"#);
    }
}

#[test]
fn unset_plain_references_are_reported() {
    let mut unset = Vec::new();
    substitute("${A:-${B}} $C ${FOO}", &defaults, &mut unset).expect("valid");
    assert_eq!(unset, ["B", "C"]);
}

#[test]
fn unused_defaults_are_not_evaluated() {
    let mut unset = Vec::new();
    assert_eq!(substitute("${A:+${A},}B", &defaults, &mut unset).as_deref(), Ok("B"));
    assert!(unset.is_empty());
    let a_set = |name: &str| (name == "A").then(|| "value".to_owned());
    assert_eq!(substitute("${A?${B}}", &a_set, &mut unset).as_deref(), Ok("value"));
    assert!(unset.is_empty());
}

#[test]
fn unicode_text_passes_through() {
    ok("grüße ${FOO} ✓", "grüße first ✓");
}

#[test]
fn a_malformed_reason_is_still_invalid() {
    assert_eq!(sub("${UNSET_VAR:?${ }}"), Err(TemplateError::Invalid));
}

#[test]
fn a_nest_resolves_to_the_depth_limit() {
    let nest = |levels: usize| "${UNSET_VAR-".repeat(levels) + "x" + &"}".repeat(levels);
    ok(&nest(MAX_DEPTH), "x");
    assert_eq!(sub(&nest(MAX_DEPTH + 1)), Err(TemplateError::Invalid));
    assert_eq!(sub(&nest(20_000)), Err(TemplateError::Invalid));
    ok(&("${FOO-".repeat(20_000) + &"}".repeat(20_000)), "first");
}

#[test]
fn a_long_line_of_references_resolves() {
    ok(&"${UNSET_VAR-x}".repeat(100_000), &"x".repeat(100_000));
}
