//! `parse` faults: each `GlobError` text, first fault left to right.

use dbmcp_miniglob::parse;

const UNCLOSED_CLASS: &str = "unclosed character class; missing ], or write [[] for a literal [";
const NEGATED: &str = "negated character classes ([!…], [^…]) are not supported yet";
const BAD_RANGE: &str =
    "invalid range in a character class; a range joins two ASCII letters or two digits, low to high";
const MULTI_CHAR: &str = "character class member lowercases to several characters; write it outside the class";
const STRAY_BRACKET: &str = "stray ]; write []] for a literal ]";
const UNCLOSED_BRACES: &str = "unclosed braces; missing }, or write [{] for a literal {";
const STRAY_BRACE: &str = "stray }; write [}] for a literal }";
const STRAY_COMMA: &str = "stray , outside braces; write [,] for a literal ,";
const NESTED: &str = "nested braces are not supported";
const EMPTY_ALTERNATIVE: &str = "empty alternative in braces";
const SINGLE_ALTERNATIVE: &str = "braces need at least two alternatives";
const DOT_IN_BRACES: &str = ". inside braces; braces stay within one segment, or write [.] for a literal .";
const CAP: &str = "braces expand to more than 64 alternatives";
const EMPTY_SEGMENT: &str = "empty segment";
const STARS: &str = "consecutive * in a segment";
const WHITESPACE: &str = "whitespace in a segment; write [ ] for a literal space";
const WHITESPACE_IN_BRACES: &str =
    "whitespace in braces; separate alternatives with a bare , as in {a,b}, or write [ ] for a literal space";
const QUOTE: &str =
    "quotes are not supported; write the name as the catalog stores it, with [\"] or [`] for a literal quote";

fn check(cases: &[(&str, &str)]) {
    for (key, text) in cases {
        assert_eq!(parse(key, '.').expect_err(key).to_string(), *text, "{key}");
    }
}

#[test]
fn segment_faults() {
    check(&[
        ("a..b", EMPTY_SEGMENT),
        (".a", EMPTY_SEGMENT),
        ("a.", EMPTY_SEGMENT),
        ("", EMPTY_SEGMENT),
        ("a**b.c", STARS),
        ("a.* b", WHITESPACE),
        ("a.b\tc", WHITESPACE),
        ("a.\"b\"", QUOTE),
        ("a.`b`", QUOTE),
    ]);
}

#[test]
fn class_faults() {
    check(&[
        ("a.[bc", UNCLOSED_CLASS),
        ("a.[]", UNCLOSED_CLASS),
        ("a.[", UNCLOSED_CLASS),
        ("a.[!b]", NEGATED),
        ("a.[^b]", NEGATED),
        ("a.[z-a]", BAD_RANGE),
        ("a.[a-9]", BAD_RANGE),
        ("a.[0-z]", BAD_RANGE),
        ("a.[_-z]", BAD_RANGE),
        ("a.[ä-ö]", BAD_RANGE),
        // Kelvin sign: folds to an ASCII `k`, but is not ASCII as written.
        ("a.[\u{212A}-z]", BAD_RANGE),
        ("a.[]-a]", BAD_RANGE),
        ("a.[İ]", MULTI_CHAR),
        ("a.b]", STRAY_BRACKET),
        ("a.]", STRAY_BRACKET),
    ]);
}

#[test]
fn brace_faults() {
    check(&[
        ("a.{b,c", UNCLOSED_BRACES),
        ("a.{", UNCLOSED_BRACES),
        ("a.b}", STRAY_BRACE),
        ("a.b,c", STRAY_COMMA),
        ("a.{b, c}", WHITESPACE_IN_BRACES),
        ("a.{b ,c}", WHITESPACE_IN_BRACES),
        ("a.{b,{c,d}}", NESTED),
        ("a.{,b}", EMPTY_ALTERNATIVE),
        ("a.{b,}", EMPTY_ALTERNATIVE),
        ("a.{b,,c}", EMPTY_ALTERNATIVE),
        ("a.{}", EMPTY_ALTERNATIVE),
        ("a.{b}", SINGLE_ALTERNATIVE),
        ("a.{b.c,d}", DOT_IN_BRACES),
        ("{a,b}.{a,b}.{a,b}.{a,b}.{a,b}.{a,b}.{a,b}", CAP),
        ("a.{b**,c}", STARS),
        // A class inside braces reads `,`, `}` and the separator as members.
        ("a.{[,],[}]", UNCLOSED_BRACES),
    ]);
}

#[test]
fn the_separator_named_in_a_brace_fault_is_the_one_given() {
    assert_eq!(
        parse("a/{b/c,d}", '/').expect_err("separator in braces").to_string(),
        "/ inside braces; braces stay within one segment, or write [/] for a literal /"
    );
}

#[test]
fn the_first_fault_left_to_right_wins() {
    check(&[
        ("a b.c**", WHITESPACE),
        ("a**.b c", STARS),
        ("a]..[", STRAY_BRACKET),
        ("[z-a]. ", BAD_RANGE),
        ("a..[", EMPTY_SEGMENT),
        ("a,b.c}", STRAY_COMMA),
        ("{a.b}", DOT_IN_BRACES),
        ("{a}.{", SINGLE_ALTERNATIVE),
        // The cap waits for the whole key to lex.
        ("{a,b}.{a,b}.{a,b}.{a,b}.{a,b}.{a,b}.{a,b}.c d", WHITESPACE),
        // A class reads to its `]`: what it holds is no fault.
        ("[ ]. ", WHITESPACE),
    ]);
}
