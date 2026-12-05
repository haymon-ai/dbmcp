//! One folded key segment: plain text or a `*` pattern.

/// One folded key segment, matched against one folded name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Segment {
    /// Plain literal text, folded.
    Exact(String),
    /// Holds `*`; tokens private.
    Glob(Glob),
}

impl Segment {
    /// Matches a folded name.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::Exact(text) => text == name,
            Self::Glob(glob) => glob.matches(name),
        }
    }

    /// The text of an `Exact` segment.
    #[must_use]
    pub fn as_exact(&self) -> Option<&str> {
        match self {
            Self::Exact(text) => Some(text),
            Self::Glob(_) => None,
        }
    }
}

/// A folded segment holding at least one `*`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Glob {
    tokens: Vec<Token>,
}

/// One piece of a [`Glob`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Token {
    /// One folded literal char.
    Char(char),
    /// Any run of chars, including none.
    Star,
}

impl Glob {
    /// Wraps lexed tokens.
    pub(crate) fn new(tokens: Vec<Token>) -> Self {
        Self { tokens }
    }

    /// Matches a folded name.
    fn matches(&self, name: &str) -> bool {
        let name: Vec<Token> = name.chars().map(Token::Char).collect();
        run(&self.tokens, &name)
    }
}

/// Reports whether `pattern` matches every name `key` matches.
///
/// A `*` of `key` is met only by a `*` of `pattern`, which absorbs any run of chars and stars.
#[must_use]
pub fn covers(pattern: &Segment, key: &Segment) -> bool {
    run(&tokens(pattern), &tokens(key))
}

/// Lists a segment's tokens; an `Exact` segment is all chars.
fn tokens(segment: &Segment) -> Vec<Token> {
    match segment {
        Segment::Exact(text) => text.chars().map(Token::Char).collect(),
        Segment::Glob(glob) => glob.tokens.clone(),
    }
}

/// Matches `pattern` against `subject`, backtracking to the last `*` on a mismatch.
///
/// A `*` of `pattern` matches any run of `subject`; a char matches the same char only.
fn run(pattern: &[Token], subject: &[Token]) -> bool {
    let (mut token, mut at) = (0, 0);
    // The last `*` seen and the subject position it resumes from.
    let mut star = None;
    while at < subject.len() {
        match pattern.get(token) {
            Some(Token::Star) => {
                star = Some((token, at));
                token += 1;
                continue;
            }
            Some(Token::Char(c)) if subject[at] == Token::Char(*c) => {
                token += 1;
                at += 1;
                continue;
            }
            _ => {}
        }
        let Some((star_at, from)) = star else {
            return false;
        };
        star = Some((star_at, from + 1));
        token = star_at + 1;
        at = from + 1;
    }
    pattern[token..].iter().all(|token| *token == Token::Star)
}

#[cfg(test)]
mod tests {
    use crate::parse;

    /// Parses `pattern` as a one-segment key.
    fn segment(pattern: &str) -> crate::Segment {
        let mut alternatives = parse(pattern, '.').expect("valid key");
        assert_eq!(alternatives.len(), 1, "{pattern}");
        let mut segments = alternatives.remove(0);
        assert_eq!(segments.len(), 1, "{pattern}");
        segments.remove(0)
    }

    #[test]
    fn matches_each_star_at_any_position() {
        let cases = [
            ("*", "anything", true),
            ("*", "", true),
            ("*_id", "order_id", true),
            ("*_id", "id", false),
            ("tenant_*", "tenant_1", true),
            ("tenant_*", "other_1", false),
            ("*_*_id", "order_user_id", true),
            ("*_*_id", "order_id", false),
            ("pii_*_ssn", "pii_shop_ssn", true),
            ("pii_*_ssn", "pii_ssn", false),
            ("a*b*c", "axxbyyc", true),
            ("a*b*c", "acb", false),
            ("ab*ba", "aba", false),
            ("ab*ba", "abba", true),
            ("ä*ß", "äxyß", true),
            ("exact", "exact", true),
            ("exact", "other", false),
        ];
        for (pattern, name, matches_name) in cases {
            assert_eq!(segment(pattern).matches(name), matches_name, "{pattern} {name}");
        }
    }

    #[test]
    fn covers_needs_a_star_of_the_pattern_for_each_star_of_the_key() {
        let cases = [
            ("*", "ssn", true),
            ("*", "tenant_*", true),
            ("*", "*", true),
            ("ssn", "ssn", true),
            ("ssn", "SSN", true),
            ("ssn", "other", false),
            ("ssn", "*", false),
            ("a*", "*", false),
            ("*_id", "user_*", false),
            ("*_id", "*_user_id", true),
            ("tenant_*", "tenant_*_x", true),
            ("*_*", "*", false),
        ];
        for (pattern, key, covered) in cases {
            assert_eq!(
                crate::covers(&segment(pattern), &segment(key)),
                covered,
                "{pattern} {key}"
            );
        }
    }
}
