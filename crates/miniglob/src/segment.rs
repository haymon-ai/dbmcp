//! One folded key segment: plain text or a `*` pattern.

/// One folded key segment, matched against one folded name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Segment {
    /// Plain literal text, folded.
    Exact(Literal),
    /// Holds `*`; tokens private.
    Glob(Glob),
}

impl Segment {
    /// Folds `text` into an `Exact` segment; `*` stays plain text.
    #[must_use]
    pub fn exact(text: &str) -> Self {
        Self::Exact(Literal(crate::fold(text)))
    }

    /// Matches a folded name.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::Exact(literal) => literal.0 == name,
            Self::Glob(glob) => glob.matches(name),
        }
    }

    /// The text of an `Exact` segment.
    #[must_use]
    pub fn as_exact(&self) -> Option<&str> {
        match self {
            Self::Exact(literal) => Some(&literal.0),
            Self::Glob(_) => None,
        }
    }
}

/// Folded literal text; built only by [`Segment::exact`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Literal(String);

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
        run(&self.tokens, name.chars().map(Token::Char))
    }
}

/// Reports whether `pattern` matches every name `key` matches.
///
/// A `*` of `key` is met only by a `*` of `pattern`, which absorbs any run of chars and stars.
#[must_use]
pub fn covers(pattern: &Segment, key: &Segment) -> bool {
    match (pattern, key) {
        (Segment::Exact(pattern), key) => key.as_exact() == Some(&pattern.0),
        (Segment::Glob(pattern), Segment::Exact(key)) => run(&pattern.tokens, key.0.chars().map(Token::Char)),
        (Segment::Glob(pattern), Segment::Glob(key)) => run(&pattern.tokens, key.tokens.iter().copied()),
    }
}

/// Matches `pattern` against `subject`, backtracking to the last `*` on a mismatch.
///
/// A `*` of `pattern` matches any run of `subject`; a char matches the same char only.
fn run<I: Iterator<Item = Token> + Clone>(pattern: &[Token], mut subject: I) -> bool {
    let mut token = 0;
    // The last `*` seen and the subject it resumes from.
    let mut star: Option<(usize, I)> = None;
    loop {
        let rest = subject.clone();
        let Some(next) = subject.next() else {
            break;
        };
        match pattern.get(token) {
            Some(Token::Star) => {
                star = Some((token, rest.clone()));
                token += 1;
                subject = rest;
                continue;
            }
            Some(Token::Char(c)) if next == Token::Char(*c) => {
                token += 1;
                continue;
            }
            _ => {}
        }
        let Some((star_at, mut from)) = star.take() else {
            return false;
        };
        from.next();
        token = star_at + 1;
        subject = from.clone();
        star = Some((star_at, from));
    }
    pattern[token..].iter().all(|token| *token == Token::Star)
}

#[cfg(test)]
mod tests {
    use crate::parse;

    /// Parses `pattern` as a one-segment key.
    fn segment(pattern: &str) -> crate::Segment {
        let mut segments = parse(pattern, '.').expect("valid key");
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
