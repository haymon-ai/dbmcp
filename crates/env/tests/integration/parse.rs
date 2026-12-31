//! `parse`: env file syntax, lookup order, line numbers, errors and warnings.

use std::path::Path;

use dbmcp_env::{LineError, LineReason, Parsed, TemplateError, Unset, parse};

fn no_env(_: &str) -> Option<String> {
    None
}

fn parse_fields(text: &str) -> Result<Parsed, Vec<LineError>> {
    parse(Path::new("/test.env"), text, &no_env, &no_env)
}

fn parse_str(text: &str) -> Result<Parsed, Vec<String>> {
    parse_fields(text).map_err(|errors| errors.iter().map(ToString::to_string).collect())
}

#[track_caller]
fn single(text: &str, key: &str, expected: &str) {
    let parsed = parse_str(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
    assert_eq!(parsed.file.get(key), Some(expected), "{text}");
}

#[test]
fn parsing_vectors() {
    for (text, key, expected) in [
        ("FOO=bar", "FOO", "bar"),
        ("FOO =bar", "FOO", "bar"),
        ("FOO= bar", "FOO", "bar"),
        (r#"FOO="bar""#, "FOO", "bar"),
        ("FOO='bar'", "FOO", "bar"),
        (r#"FOO="escaped\"bar""#, "FOO", r#"escaped"bar"#),
        (r#"FOO="\"quoted\"""#, "FOO", r#""quoted""#),
        (r#"FOO="'d'""#, "FOO", "'d'"),
        ("OPTION_A: 1", "OPTION_A", "1"),
        ("OPTION_A: Foo=bar", "OPTION_A", "Foo=bar"),
        ("OPTION_A=1:B", "OPTION_A", "1:B"),
        ("export OPTION_A=2", "OPTION_A", "2"),
        (r"export OPTION_B='\n'", "OPTION_B", r"\n"),
        ("export exportFoo=2", "exportFoo", "2"),
        ("exportFOO=2", "exportFOO", "2"),
        ("export_FOO =2", "export_FOO", "2"),
        ("export.FOO= 2", "export.FOO", "2"),
        ("export\tOPTION_A=2", "OPTION_A", "2"),
        ("  export OPTION_A=2", "OPTION_A", "2"),
        ("\texport OPTION_A=2", "OPTION_A", "2"),
        (r#"export OPTION_A="export A""#, "OPTION_A", "export A"),
        (r#"FOO="bar\nbaz""#, "FOO", "bar\nbaz"),
        (r"FOO=a\tb", "FOO", r"a\tb"),
        (r#"FOO="a\tb""#, "FOO", "a\tb"),
        (
            r#"KEY="Z\aZ\bZ\fZ\nZ\rZ\tZ\vZ\\Z\0123Z""#,
            "KEY",
            "Z\u{7}Z\u{8}Z\u{c}Z\nZ\rZ\tZ\u{b}Z\\ZSZ",
        ),
        ("FOO.BAR=foobar", "FOO.BAR", "foobar"),
        ("FOO=foobar=", "FOO", "foobar="),
        ("FOO=bar ", "FOO", "bar"),
        ("FOO=bar # this is foo", "FOO", "bar"),
        ("FOO=bar #this is foo", "FOO", "bar"),
        ("FOO=bar #", "FOO", "bar"),
        ("FOO=123#not-an-inline-comment", "FOO", "123#not-an-inline-comment"),
        (r#"FOO="bar#baz""#, "FOO", "bar#baz"),
        (r##"FOO="bar#baz"#"##, "FOO", "bar#baz"),
        (r#"FOO="bar#baz" # comment"#, "FOO", "bar#baz"),
        ("FOO='bar#baz' # comment", "FOO", "bar#baz"),
        (r#"FOO="bar#baz#bang" # comment"#, "FOO", "bar#baz#bang"),
        (r#"FOO="ba#r""#, "FOO", "ba#r"),
        ("FOO='ba#r'", "FOO", "ba#r"),
        (r#"FOO="bar\n\ b\az""#, "FOO", "bar\n\\ b\u{7}z"),
        (r#"FOO="bar\\\n\ b\az""#, "FOO", "bar\\\n\\ b\u{7}z"),
        (r#"FOO="bar\\r\ b\az""#, "FOO", "bar\\r\\ b\u{7}z"),
        (r#"FOO="bar\nbaz\\""#, "FOO", "bar\nbaz\\"),
        (r#"="value""#, "", "value"),
        (" KEY =value", "KEY", "value"),
        ("   KEY=value", "KEY", "value"),
        ("\tKEY=value", "KEY", "value"),
        (r#"KEY="\0123""#, "KEY", "S"),
        (r#"KEY="\x07""#, "KEY", r"\x07"),
        (r#"KEY="\u12e4""#, "KEY", r"\u12e4"),
        (r#"KEY="\U00101234""#, "KEY", r"\U00101234"),
    ] {
        single(text, key, expected);
    }
}

#[test]
fn bad_key_character_is_an_error_without_echo() {
    let errors = parse_str("lol$wut").expect_err("invalid key");
    assert_eq!(errors, ["line 1: unexpected character in variable name"]);
}

#[test]
fn unterminated_quotes() {
    for text in [
        r#"KEY=""#,
        r#"KEY="value"#,
        r#"KEY="value\""#,
        r#"KEY="value'"#,
        "KEY='",
        "KEY='value",
        r"KEY='value\'",
        r#"KEY='value""#,
    ] {
        let errors = parse_str(text).expect_err(text);
        assert_eq!(errors, ["line 1: unterminated quoted value"], "{text}");
    }
}

#[test]
fn keys_record_their_line() {
    let parsed = parse_str("# c\nA=1\n\nB=\"x\ny\"\nC=3\n").expect("valid");
    assert_eq!(parsed.file.get_with_line("A"), Some(("1", 2)));
    assert_eq!(parsed.file.get_with_line("B"), Some(("x\ny", 4)));
    assert_eq!(parsed.file.get_with_line("C"), Some(("3", 6)));
}

#[test]
fn later_keys_override_earlier_ones() {
    single("A=1\nA=2", "A", "2");
}

#[test]
fn expansion_prefers_process_env_then_earlier_keys() {
    let process = |name: &str| (name == "HOST").then(|| "process".to_owned());
    let text = "HOST=file\nPORT=5432\nURL=${HOST}:${PORT}\nRAW='${HOST}'\nESC=\"\\$HOST\"\n";
    let parsed = parse(Path::new("/t.env"), text, &process, &no_env).expect("valid");
    assert_eq!(parsed.file.get("URL"), Some("process:5432"));
    assert_eq!(parsed.file.get("RAW"), Some("${HOST}"));
    assert_eq!(parsed.file.get("ESC"), Some("$HOST"));
}

#[test]
fn inherited_keys_take_the_process_value() {
    let process = |name: &str| (name == "SET").then(|| "v".to_owned());
    let parsed = parse(Path::new("/t.env"), "SET\nUNSET\nLAST", &process, &no_env).expect("valid");
    assert_eq!(parsed.file.get("SET"), Some("v"));
    assert_eq!(parsed.file.get("UNSET"), None);
}

#[test]
fn earlier_files_rank_after_process_env_and_this_file() {
    let process = |name: &str| (name == "P").then(|| "process".to_owned());
    let earlier = |name: &str| ["P", "A", "B", "C"].contains(&name).then(|| format!("earlier-{name}"));
    let text = "A=here\nX=${P},${A},${B}\nC\nMISSING\n";
    let parsed = parse(Path::new("/t.env"), text, &process, &earlier).expect("valid");
    assert_eq!(parsed.file.get("X"), Some("process,here,earlier-B"));
    assert_eq!(
        parsed.file.get("C"),
        Some("earlier-C"),
        "a bare key inherits from earlier files"
    );
    assert_eq!(parsed.file.get("MISSING"), None);
}

#[test]
fn bom_is_stripped() {
    single("\u{feff}KEY=v", "KEY", "v");
}

#[test]
fn errors_are_collected_and_name_the_line() {
    let errors = parse_str("A B=1\nok=1\nC=${REQ:?set it}\nx$=2\n").expect_err("invalid");
    assert_eq!(
        errors,
        [
            "line 1: key cannot contain a space",
            "line 3: C: required variable REQ is missing a value: set it",
            "line 4: unexpected character in variable name",
        ]
    );
}

#[test]
fn a_failed_reference_names_its_key_and_keeps_the_template_error() {
    let errors = parse_fields("A B=1\nC=${REQ:?set it}\nD=${\n").expect_err("invalid");
    let template = |line, key: &str, error| LineError {
        line,
        reason: LineReason::Template {
            key: key.to_owned(),
            error,
        },
    };
    let required = TemplateError::MissingRequired {
        name: "REQ".to_owned(),
        reason: "set it".to_owned(),
    };
    assert_eq!(
        errors,
        [
            LineError {
                line: 1,
                reason: LineReason::Syntax("key cannot contain a space"),
            },
            template(2, "C", required),
            template(3, "D", TemplateError::Invalid),
        ]
    );
}

#[test]
fn unset_references_warn() {
    let parsed = parse_str("A=${MISSING}x\n").expect("valid");
    assert_eq!(parsed.file.get("A"), Some("x"));
    assert_eq!(
        parsed.warnings,
        [Unset {
            line: 1,
            key: "A".to_owned(),
            name: "MISSING".to_owned(),
        }]
    );
}

#[test]
fn blank_and_comment_lines_are_skipped() {
    for text in ["\n", "\r\n", "\t\t ", "# Comment", "\t # comment"] {
        let parsed = parse_str(text).expect("valid");
        assert!(parsed.file.is_empty(), "{text:?}");
    }
}

#[test]
fn text_after_a_closing_quote_is_an_error() {
    const AFTER_QUOTE: &str = "unexpected text after quoted value";
    for (text, line) in [
        ("DBMCP_DB_HOST='db' DBMCP_DB_READONLY=false", 1),
        (r#"FOO="bar" junk"#, 1),
        ("OK=1\nFOO='bar'x", 2),
        ("FOO=\"a\nb\" BAR=1", 1),
    ] {
        let errors = parse_str(text).expect_err(text);
        assert_eq!(errors, [format!("line {line}: {AFTER_QUOTE}")], "{text:?}");
    }
}

#[test]
fn blanks_after_a_closing_quote_are_allowed() {
    let parsed = parse_str("A='1'  \t\nB=\"2\"\r\nC=3").expect("valid");
    assert_eq!(parsed.file.get("A"), Some("1"));
    assert_eq!(parsed.file.get("B"), Some("2"));
    assert_eq!(parsed.file.get("C"), Some("3"));
}
